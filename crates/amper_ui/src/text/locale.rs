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

    /// Pick the row for a whole number of things: `id.one`, `id.few`, `id.other` and so on, by
    /// [`PluralCategory::of`]. A language without the exact row uses its `id.other` row. After that comes
    /// the default locale with its own plural rule, then the row `id` itself.
    pub fn get_plural<'a>(
        &'a self,
        id: &'a str,
        count: u64,
        locale: &str,
        default: &str,
    ) -> &'a str {
        [locale, default]
            .into_iter()
            .find_map(|tag| {
                [PluralCategory::of(tag, count), PluralCategory::Other]
                    .into_iter()
                    .find_map(|c| self.lookup(&format!("{id}.{}", c.name()), tag, tag))
            })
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

/// The grammatical form a language uses with a counted noun, as named by Unicode CLDR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluralCategory {
    /// A form of its own for none, as in Arabic.
    Zero,
    /// The singular. Some languages also use it for numbers such as 21.
    One,
    /// The dual, as in Arabic.
    Two,
    /// A form for small numbers, such as 2 to 4 in Polish.
    Few,
    /// A form for larger numbers, such as 5 in Polish.
    Many,
    /// Everything else. Every language has it.
    Other,
}

impl PluralCategory {
    /// The suffix of the matching message ID.
    pub fn name(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }

    /// The CLDR 48 cardinal rule for a whole number. A language not listed here uses the English rule:
    /// one for 1, other for the rest.
    pub fn of(locale: &str, n: u64) -> Self {
        use PluralCategory::*;
        let mut tags = locale.split(['-', '_']).map(str::to_ascii_lowercase);
        let language = tags.next().unwrap_or_default();
        let (ten, hundred) = (n % 10, n % 100);
        let teen = (11..=14).contains(&hundred);
        let million = n != 0 && n.is_multiple_of(1_000_000);
        match language.as_str() {
            "bm" | "bo" | "dz" | "id" | "ig" | "ii" | "in" | "ja" | "jv" | "jw" | "km" | "ko"
            | "lo" | "ms" | "my" | "sah" | "sg" | "su" | "th" | "to" | "vi" | "wo" | "yo"
            | "yue" | "zh" => Other,
            "ak" | "am" | "as" | "bn" | "doi" | "fa" | "ff" | "gu" | "guw" | "hi" | "hy"
            | "kab" | "kn" | "ln" | "mg" | "nso" | "pa" | "pcm" | "si" | "ti" | "wa" | "zu"
                if n <= 1 =>
            {
                One
            }
            "fr" if n <= 1 => One,
            "pt" if n == 1 || (n == 0 && !tags.any(|tag| tag == "pt")) => One,
            "ca" | "es" | "fr" | "it" | "pt" if million => Many,
            "be" | "ru" | "uk" => match ten {
                1 if !teen => One,
                2..=4 if !teen => Few,
                _ => Many,
            },
            "pl" => match ten {
                _ if n == 1 => One,
                2..=4 if !teen => Few,
                _ => Many,
            },
            "bs" | "hr" | "sh" | "sr" => match ten {
                1 if !teen => One,
                2..=4 if !teen => Few,
                _ => Other,
            },
            "cs" | "sk" => match n {
                1 => One,
                2..=4 => Few,
                _ => Other,
            },
            "dsb" | "hsb" | "sl" => match hundred {
                1 => One,
                2 => Two,
                3 | 4 => Few,
                _ => Other,
            },
            "lt" => match ten {
                0 => Other,
                _ if (11..=19).contains(&hundred) => Other,
                1 => One,
                _ => Few,
            },
            "lv" | "prg" => match ten {
                0 => Zero,
                _ if (11..=19).contains(&hundred) => Zero,
                1 => One,
                _ => Other,
            },
            "mo" | "ro" => match hundred {
                _ if n == 1 => One,
                1..=19 => Few,
                _ if n == 0 => Few,
                _ => Other,
            },
            "is" | "mk" if ten == 1 && hundred != 11 => One,
            "is" | "mk" => Other,
            "ceb" | "fil" | "tl" if !matches!(ten, 4 | 6 | 9) => One,
            "ceb" | "fil" | "tl" => Other,
            "ar" | "ars" => match hundred {
                _ if n == 0 => Zero,
                _ if n == 1 => One,
                _ if n == 2 => Two,
                3..=10 => Few,
                11..=99 => Many,
                _ => Other,
            },
            "he" | "iw" if n == 2 => Two,
            "cy" => match n {
                0 => Zero,
                1 => One,
                2 => Two,
                3 => Few,
                6 => Many,
                _ => Other,
            },
            "ga" => match n {
                1 => One,
                2 => Two,
                3..=6 => Few,
                7..=10 => Many,
                _ => Other,
            },
            "gd" => match n {
                1 | 11 => One,
                2 | 12 => Two,
                3..=19 => Few,
                _ => Other,
            },
            "mt" => match hundred {
                _ if n == 1 => One,
                _ if n == 2 => Two,
                _ if n == 0 => Few,
                3..=10 => Few,
                11..=19 => Many,
                _ => Other,
            },
            "br" => match ten {
                1 if !matches!(hundred, 11 | 71 | 91) => One,
                2 if !matches!(hundred, 12 | 72 | 92) => Two,
                3 | 4 | 9 if !matches!(hundred / 10, 1 | 7 | 9) => Few,
                _ if million => Many,
                _ => Other,
            },
            _ if n == 1 => One,
            _ => Other,
        }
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

#[test]
fn plural_rows_follow_each_language() {
    use PluralCategory::*;
    for (locale, expected) in [
        (
            "en-GB",
            [Other, One, Other, Other, Other, Other, Other, Other],
        ),
        ("xx", [Other, One, Other, Other, Other, Other, Other, Other]),
        ("ja", [Other; 8]),
        ("vi", [Other; 8]),
        ("fr", [One, One, Other, Other, Other, Other, Other, Many]),
        ("pt-BR", [One, One, Other, Other, Other, Other, Other, Many]),
        (
            "pt_PT",
            [Other, One, Other, Other, Other, Other, Other, Many],
        ),
        ("RU", [Many, One, Few, Many, Many, One, Few, Many]),
        ("pl", [Many, One, Few, Many, Many, Many, Few, Many]),
        ("cs", [Other, One, Few, Other, Other, Other, Other, Other]),
        ("lt", [Other, One, Few, Few, Other, One, Few, Other]),
        ("lv", [Zero, One, Other, Other, Zero, One, Other, Zero]),
        ("ro", [Few, One, Few, Few, Few, Other, Other, Other]),
        ("sl", [Other, One, Two, Other, Other, Other, Other, Other]),
        ("ar", [Zero, One, Two, Few, Many, Many, Many, Other]),
        ("he", [Other, One, Two, Other, Other, Other, Other, Other]),
    ] {
        let found = [0, 1, 2, 5, 11, 21, 22, 1_000_000].map(|n| PluralCategory::of(locale, n));
        assert_eq!(found, expected, "{locale}");
    }

    let t: StringTable = serde_json::from_str(
        r#"{
            "coins.one": {"en": "{n} coin", "pl": "{n} moneta"},
            "coins.few": {"pl": "{n} monety"},
            "coins.other": {"en": "{n} coins", "pl": "{n} monet"},
            "gems": {"en": "Gems: {n}"}
        }"#,
    )
    .unwrap();
    let get = |id, n, locale| t.get_plural(id, n, locale, "en");
    assert_eq!(get("coins", 1, "pl-PL"), "{n} moneta");
    assert_eq!(get("coins", 3, "pl-PL"), "{n} monety");
    // The table has no `many` row.
    assert_eq!(get("coins", 5, "pl-PL"), "{n} monet");
    // French counts zero as one. The English text it falls back to does not.
    assert_eq!(get("coins", 0, "fr"), "{n} coins");
    assert_eq!(get("gems", 1, "pl"), "Gems: {n}");
    assert_eq!(get("missing", 1, "pl"), "missing");
}
