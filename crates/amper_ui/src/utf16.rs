//! Positions in text as platform text fields count them, in UTF-16 units.

/// How many units `text` takes.
pub(crate) fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

/// The byte offset `count` units into `text`: the start of a character that `count` would split, and the end of
/// the text for a count past it.
pub(crate) fn from_utf16(text: &str, count: u32) -> usize {
    let mut remaining = count as usize;
    for (byte, code) in text.char_indices() {
        if remaining < code.len_utf16() {
            return byte;
        }
        remaining -= code.len_utf16();
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_never_split_a_character() {
        // One, two, three and four bytes; the last takes two units.
        let text = "a\u{e9}\u{20ac}\u{1f600}";
        assert_eq!(utf16_len(text), 5);
        let offsets: Vec<usize> = (0..=6).map(|count| from_utf16(text, count)).collect();
        assert_eq!(offsets, [0, 1, 3, 6, 6, 10, 10]);
        assert_eq!((utf16_len(""), from_utf16("", 3)), (0, 0));
    }
}
