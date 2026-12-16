//! Shared display-name syntax and content rules.

const PLAYER_FORMAT: &str =
    "Names are 3 to 16 letters, digits, spaces, _ - or . and need a letter. Pick another name.";
const ROOM_FORMAT: &str =
    "Game names are 3 to 24 letters, digits, spaces or _ - . ' characters. Pick another name.";
const RESERVED: &str =
    "That name uses a reserved player, staff, or server label. Pick another name.";
const BLOCKED: &str = "That name contains blocked language. Pick another name.";

const RESERVED_WORDS: &[&str] = &[
    "admin",
    "administrator",
    "moderator",
    "mod",
    "server",
    "staff",
    "gamemaster",
    "official",
];

/// Names the calling game wants refused in addition to the engine's generic staff and
/// server labels. Pass it to the `*_with` functions; the plain functions use an empty policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct NamePolicy<'a> {
    pub extra_reserved: &'a [&'a str],
}
const STAFF_TITLES: &[&str] = &["admin", "administrator", "moderator", "gamemaster"];
const PROFANITY: &[&str] = &[
    "arsehole",
    "asshole",
    "bastard",
    "bitch",
    "bitches",
    "bullshit",
    "cocksucker",
    "cunt",
    "dickhead",
    "douchebag",
    "fag",
    "faggot",
    "fuck",
    "fucked",
    "fucker",
    "fuckers",
    "fucking",
    "fuckwit",
    "motherfucker",
    "motherfucking",
    "nigga",
    "nigger",
    "retard",
    "retarded",
    "shit",
    "shithead",
    "shitty",
    "slut",
    "twat",
    "whore",
];

pub fn player(raw: &str) -> Result<String, &'static str> {
    player_with(raw, NamePolicy::default())
}

pub fn player_with(raw: &str, policy: NamePolicy<'_>) -> Result<String, &'static str> {
    let raw = raw.trim_matches(' ');
    if raw.starts_with('[') {
        let (tag, suffix) = raw.split_once("] ").ok_or(PLAYER_FORMAT)?;
        let tag = &tag[1..];
        if !valid_clan_tag_with(tag, policy) {
            return Err("Clan tags use 1 to 6 letters or digits inside brackets.");
        }
        let name = format!("[{tag}] {}", normalize(suffix, false, policy)?);
        if name.len() > 16 {
            return Err("The tag and player name together must fit in 16 characters.");
        }
        return Ok(name);
    }
    normalize(raw, false, policy)
}

/// Account names cannot use a clan tag or the server's guest marker.
pub fn username(raw: &str) -> Result<String, &'static str> {
    username_with(raw, NamePolicy::default())
}

pub fn username_with(raw: &str, policy: NamePolicy<'_>) -> Result<String, &'static str> {
    let name = normalize(raw, false, policy)?;
    if name.eq_ignore_ascii_case("guest") || name.to_ascii_lowercase().starts_with("guest ") {
        return Err(RESERVED);
    }
    Ok(name)
}

pub fn valid_clan_tag(tag: &str) -> bool {
    valid_clan_tag_with(tag, NamePolicy::default())
}

pub fn valid_clan_tag_with(tag: &str, policy: NamePolicy<'_>) -> bool {
    (1..=6).contains(&tag.len())
        && tag.bytes().all(|b| b.is_ascii_alphanumeric())
        && content_error_with(tag, policy).is_none()
}

/// Call on a normalized player name.
pub fn clan_tag(name: &str) -> Option<&str> {
    name.strip_prefix('[')?.split_once("] ").map(|(tag, _)| tag)
}

pub fn room(raw: &str) -> Result<String, &'static str> {
    room_with(raw, NamePolicy::default())
}

pub fn room_with(raw: &str, policy: NamePolicy<'_>) -> Result<String, &'static str> {
    normalize(raw, true, policy)
}

fn normalize(raw: &str, room: bool, policy: NamePolicy<'_>) -> Result<String, &'static str> {
    let limit = if room { 24 } else { 16 };
    let valid_char =
        |ch: u8| ch.is_ascii_alphanumeric() || b" _-.".contains(&ch) || room && ch == b'\'';
    let normalized = raw
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let valid = (3..=limit).contains(&normalized.len())
        && normalized.bytes().any(|ch| ch.is_ascii_alphabetic())
        && normalized.bytes().all(valid_char);
    if let Some(error) = content_error_with(if valid { &normalized } else { raw }, policy) {
        return Err(error);
    }
    if !valid {
        return Err(if room { ROOM_FORMAT } else { PLAYER_FORMAT });
    }
    Ok(normalized)
}

pub fn content_error(name: &str) -> Option<&'static str> {
    content_error_with(name, NamePolicy::default())
}

pub fn content_error_with(name: &str, policy: NamePolicy<'_>) -> Option<&'static str> {
    let text: Vec<_> = name.chars().collect();
    let trimmed = name.trim().chars().collect::<Vec<_>>();
    let staff_prefix = STAFF_TITLES
        .iter()
        .any(|word| spelling(&trimmed, word).is_some());
    let staff_suffix = (0..trimmed.len()).any(|start| {
        STAFF_TITLES.iter().any(|word| {
            spelling(&trimmed[start..], word)
                .is_some_and(|end| trimmed[start + end..].iter().all(char::is_ascii_digit))
        })
    });
    let bot_prefix = spelling(&trimmed, "bot")
        .is_some_and(|end| !trimmed.get(end).is_some_and(|ch| is_letter(*ch)));
    if staff_prefix
        || staff_suffix
        || bot_prefix
        || find(&text, 0, RESERVED_WORDS).is_some()
        || find(&text, 0, policy.extra_reserved).is_some()
    {
        Some(RESERVED)
    } else {
        find(&text, 0, PROFANITY).map(|_| BLOCKED)
    }
}

pub fn filter_profanity(text: &str) -> String {
    let chars = text.chars().collect::<Vec<_>>();
    let mut output = String::with_capacity(text.len());
    let mut from = 0;
    while let Some((start, end)) = find(&chars, from, PROFANITY) {
        output.extend(&chars[from..start]);
        let len = chars[start..end].iter().map(|ch| ch.len_utf16()).sum();
        output.extend(std::iter::repeat_n('*', len));
        from = end;
    }
    output.extend(&chars[from..]);
    output
}

fn fold(ch: char) -> char {
    // .NET invariant regex case folding includes the Kelvin sign in [a-z].
    if ch == 'K' {
        'k'
    } else {
        ch.to_ascii_lowercase()
    }
}

fn is_letter(ch: char) -> bool {
    fold(ch).is_ascii_lowercase()
}

fn is_word(ch: char) -> bool {
    is_letter(ch) || ch.is_ascii_digit()
}

fn spelling(text: &[char], word: &str) -> Option<usize> {
    let mut end = 0;
    for (index, letter) in word.bytes().enumerate() {
        if index > 0 {
            while text
                .get(end)
                .is_some_and(|ch| ch.is_whitespace() || "._'-".contains(*ch))
            {
                end += 1;
            }
        }
        let ch = fold(*text.get(end)?);
        let equivalents = match letter {
            b'a' => "a4@",
            b'b' => "b8",
            b'e' => "e3",
            b'g' => "g69",
            b'i' => "i1!",
            b'l' => "l1",
            b'o' => "o0",
            b's' => "s5$",
            b't' => "t7+",
            b'z' => "z2",
            _ if ch == char::from(letter) => "",
            _ => return None,
        };
        if !equivalents.is_empty() && !equivalents.contains(ch) {
            return None;
        }
        end += 1;
    }
    Some(end)
}

fn find(text: &[char], from: usize, words: &[&str]) -> Option<(usize, usize)> {
    for start in from..text.len() {
        if start > 0 && is_word(text[start - 1]) {
            continue;
        }
        for word in words {
            let Some(length) = spelling(&text[start..], word) else {
                continue;
            };
            let mut end = start + length;
            while text.get(end).is_some_and(char::is_ascii_digit) {
                end += 1;
            }
            if !text.get(end).is_some_and(|ch| is_word(*ch)) {
                return Some((start, end));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_staff_and_server_labels_are_reserved() {
        for name in ["Admin", "Server", "Moderator"] {
            assert_eq!(content_error(name), Some(RESERVED));
        }
    }

    #[test]
    fn callers_can_reserve_their_own_names() {
        let policy = NamePolicy {
            extra_reserved: &["brand"],
        };
        assert_eq!(player("Brand"), Ok("Brand".into()));
        assert!(valid_clan_tag("Brand"));
        assert_eq!(content_error_with("Brand", policy), Some(RESERVED));
        assert_eq!(player_with("Brand", policy), Err(RESERVED));
        assert_eq!(username_with("Brand", policy), Err(RESERVED));
        assert_eq!(room_with("Brand", policy), Err(RESERVED));
        assert!(!valid_clan_tag_with("Brand", policy));
    }
}
