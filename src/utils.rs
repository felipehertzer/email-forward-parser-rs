//! Text clean-up before parsing, and the split the parser reads headers with.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::charset;
use crate::regexs::{Pattern, is_py_space};
use crate::tables::NON_GRAPHIC;

/// A run of RFC 2047 encoded words ("=?utf-8?q?caf=C3=A9?="), where adjacent words may be
/// separated by spaces or tabs that are not part of the decoded text. The encoded text cannot
/// contain "?" and a word never spans lines.
static ENCODED_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    let word = r"=\?[^?\s\x1C-\x1F]+\?[bBqQ]\?[^?\n]*\?=";
    Regex::new(&format!(r"{word}(?:[ \t]*{word})*")).expect("valid pattern")
});

/// `email.header.ecre`: one encoded word, as `decode_header()` splits a line with it.
static ENCODED_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=\?([^?]*?)\?([qQbB])\?(.*?)\?=").expect("valid pattern"));

/// `email.quoprimime.header_decode()`'s escape.
static QUOTED_BYTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=[a-fA-F0-9]{2}").expect("valid pattern"));

/// Whether a character is kept: letters, marks, numbers, punctuation, symbols, separators,
/// and the tab, line feed and carriage return.
pub fn is_graphic(c: char) -> bool {
    NON_GRAPHIC
        .binary_search_by(|&(start, end)| {
            if end < c {
                std::cmp::Ordering::Less
            } else if start > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_err()
}

/// Drop every character [`is_graphic`] rejects.
pub fn remove_non_graphic(s: &str) -> Cow<'_, str> {
    match s.find(|c| !is_graphic(c)) {
        None => Cow::Borrowed(s),
        Some(first) => {
            let mut kept = String::with_capacity(s.len());
            kept.push_str(&s[..first]);
            kept.extend(s[first..].chars().filter(|&c| is_graphic(c)));
            Cow::Owned(kept)
        }
    }
}

/// Clean text before it is parsed: drop the characters [`is_graphic`] rejects and decode
/// RFC 2047 encoded words where they stand.
///
/// Encoded words are decoded in place: decoding the whole text as one header would join every
/// line into one, so no line-anchored pattern could match. A run that cannot be decoded (an
/// unknown charset, broken base64) is kept as written.
pub fn preprocess_string(s: &str) -> String {
    let s = remove_non_graphic(s);
    // U+FEFF is non-graphic, so the Python package's replace() of it has nothing left to do.
    ENCODED_WORDS
        .replace_all(&s, |captures: &Captures<'_>| {
            let words = &captures[0];
            decode_encoded_words(words).unwrap_or_else(|| words.to_owned())
        })
        .into_owned()
}

/// One run of encoded words, as `email.header.decode_header()` and then
/// `bytes.decode(charset or "ascii", errors="replace")` read it; `None` where Python raises.
fn decode_encoded_words(words: &str) -> Option<String> {
    let mut text = String::new();
    for (bytes, charset) in decode_header(words)? {
        text.push_str(&charset::decode(
            charset.as_deref().unwrap_or("ascii"),
            &bytes,
        )?);
    }
    Some(text)
}

/// A word of `decode_header()`: its text, and for an encoded word its encoding and charset.
struct Word {
    text: String,
    encoded: Option<(char, String)>,
}

/// `email.header.decode_header()` on a string: (bytes, lowercase charset) pairs, `None` for
/// text outside encoded words. `None` where Python raises `HeaderParseError`.
fn decode_header(header: &str) -> Option<Vec<(Vec<u8>, Option<String>)>> {
    if !ENCODED_WORD.is_match(header) {
        return Some(vec![(raw_unicode_escape(header), None)]);
    }
    let mut words: Vec<Word> = Vec::new();
    for line in py_splitlines(header) {
        // The text before each encoded word, then the word; then the text after the last one.
        let mut pieces: Vec<(&str, Option<regex::Captures<'_>>)> = Vec::new();
        let mut last = 0;
        for captures in ENCODED_WORD.captures_iter(line) {
            let whole = captures.get(0).expect("group 0 always participates");
            pieces.push((&line[last..whole.start()], Some(captures)));
            last = whole.end();
        }
        pieces.push((&line[last..], None));
        for (index, (unencoded, word)) in pieces.into_iter().enumerate() {
            let unencoded = if index == 0 {
                unencoded.trim_start_matches(is_py_space)
            } else {
                unencoded
            };
            if !unencoded.is_empty() {
                words.push(Word {
                    text: unencoded.to_owned(),
                    encoded: None,
                });
            }
            if let Some(captures) = word {
                let encoding = captures[2]
                    .chars()
                    .next()
                    .expect("one letter")
                    .to_ascii_lowercase();
                words.push(Word {
                    text: captures[3].to_owned(),
                    encoded: Some((encoding, captures[1].to_lowercase())),
                });
            }
        }
    }
    // Whitespace between two encoded words is no part of the text.
    let dropped: Vec<usize> = (2..words.len())
        .filter(|&n| {
            words[n].encoded.is_some()
                && words[n - 2].encoded.is_some()
                && !words[n - 1].text.is_empty()
                && words[n - 1].text.chars().all(is_py_space)
        })
        .map(|n| n - 1)
        .collect();
    for index in dropped.into_iter().rev() {
        words.remove(index);
    }

    let mut collapsed: Vec<(Vec<u8>, Option<String>)> = Vec::new();
    for word in words {
        let (bytes, charset) = match word.encoded {
            None => (raw_unicode_escape(&word.text), None),
            Some(('q', charset)) => (
                raw_unicode_escape(&header_decode(&word.text)),
                Some(charset),
            ),
            Some((_, charset)) => {
                // Postel's law: add missing padding.
                let mut text = word.text;
                let missing = text.chars().count() % 4;
                if missing != 0 {
                    text.push_str(&"==="[..4 - missing]);
                }
                (a2b_base64(&raw_unicode_escape(&text))?, Some(charset))
            }
        };
        match collapsed.last_mut() {
            Some((last, last_charset)) if *last_charset == charset => {
                if charset.is_none() {
                    last.push(b' ');
                }
                last.extend_from_slice(&bytes);
            }
            _ => collapsed.push((bytes, charset)),
        }
    }
    Some(collapsed)
}

/// `email.quoprimime.header_decode()`: "_" is a space and "=XX" the character U+00XX.
fn header_decode(text: &str) -> String {
    let text = text.replace('_', " ");
    QUOTED_BYTE
        .replace_all(&text, |captures: &Captures<'_>| {
            let code = u8::from_str_radix(&captures[0][1..], 16).expect("two hex digits");
            char::from(code).to_string()
        })
        .into_owned()
}

/// `str.encode("raw-unicode-escape")`: a byte for U+0000..U+00FF, an escape for the rest.
fn raw_unicode_escape(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c) {
            code @ 0..=0xFF => bytes.push(u8::try_from(code).expect("in range")),
            code @ 0x100..=0xFFFF => bytes.extend_from_slice(format!("\\u{code:04x}").as_bytes()),
            code => bytes.extend_from_slice(format!("\\U{code:08x}").as_bytes()),
        }
    }
    bytes
}

/// CPython 3.15's `binascii.a2b_base64()`: characters outside the alphabet and "=" are
/// skipped, and the data must end on a whole quantum or on one padded with "=". `None` where
/// Python raises.
pub(crate) fn a2b_base64(data: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(data.len() / 4 * 3);
    let (mut quad, mut left, mut pads) = (0u8, 0u8, 0usize);
    for &byte in data {
        let value = match byte {
            b'=' => {
                if quad >= 2 {
                    pads += 1;
                }
                continue;
            }
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        pads = 0;
        match quad {
            0 => left = value,
            1 => {
                decoded.push((left << 2) | (value >> 4));
                left = value & 0x0F;
            }
            2 => {
                decoded.push((left << 4) | (value >> 2));
                left = value & 0x03;
            }
            _ => decoded.push((left << 6) | value),
        }
        quad = (quad + 1) % 4;
    }
    match (quad, pads) {
        (1, _) | (2, 0..=1) | (3, 0) => None,
        _ => Some(decoded),
    }
}

/// Python's `str.splitlines()`.
pub(crate) fn py_splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        let end = match c {
            '\r' if chars.peek().is_some_and(|&(_, next)| next == '\n') => {
                chars.next();
                index + 2
            }
            '\n' | '\r' | '\u{B}' | '\u{C}' | '\u{1C}' | '\u{1D}' | '\u{1E}' | '\u{85}'
            | '\u{2028}' | '\u{2029}' => index + c.len_utf8(),
            _ => continue,
        };
        lines.push(&text[start..index]);
        start = end;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The named groups of a match at the start of `s` (Python's `pattern.match(s).groupdict()`).
pub(crate) fn find_named_matches<'h>(pattern: &Pattern, s: &'h str) -> Option<Captures<'h>> {
    // The leftmost match starts at 0 whenever one can, and is then the one match() finds.
    pattern
        .regex
        .captures(s)
        .filter(|captures| captures.get(0).is_some_and(|whole| whole.start() == 0))
}

/// Split `s` around each match of `pattern`, keeping the match and its groups as pieces.
///
/// For each match, the text before it, the whole match, then each group whose span differs
/// from the one before it. A match at the start leaves an empty first piece; the text after
/// the last match is the last piece.
pub(crate) fn split_with_regexp<'h>(pattern: &Pattern, s: &'h str) -> Vec<&'h str> {
    let mut result = Vec::new();
    let mut previous_end = 0;
    for (index, captures) in pattern.captures_iter(s).enumerate() {
        let whole = captures.get(0).expect("group 0 always participates");
        if index == 0 && whole.start() == 0 {
            result.push("");
        }
        let mut previous_span = None;
        // Every group of the patterns this splits with takes part in each match.
        for group in captures.iter().flatten() {
            let span = Some(group.range());
            if span == previous_span {
                continue;
            }
            previous_span = span;
            if previous_end < group.start() {
                result.push(&s[previous_end..group.start()]);
            }
            result.push(group.as_str());
            previous_end = group.end();
        }
    }
    if result.is_empty() {
        return vec![s];
    }
    if previous_end < s.len() {
        result.push(&s[previous_end..]);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regexs::Pattern;

    #[test]
    fn preprocess_removes_control_characters_but_preserves_line_breaks() {
        assert_eq!(
            preprocess_string("Fwd:\x00 Hello\nNext"),
            "Fwd: Hello\nNext"
        );
    }

    #[test]
    fn undecodable_encoded_words_are_kept_verbatim() {
        assert_eq!(
            preprocess_string("a =?x-unknown?q?b?= c"),
            "a =?x-unknown?q?b?= c"
        );
        assert_eq!(preprocess_string("=?utf-8?q?=FF?="), "\u{FFFD}");
        assert_eq!(preprocess_string("=?utf-8?q?a?= \t=?utf-8?q?b?="), "ab");
    }

    #[test]
    fn encoded_words_decode_as_decode_header_does() {
        // Expected values from utils.preprocess_string() on CPython 3.15.
        for (input, output) in [
            ("=?UTF-8?Q?Fwd:_Original_subject?=", "Fwd: Original subject"),
            ("=?utf-8?b?Y2Fmw6k=?=", "café"),
            ("=?utf-8?b?Y2Fmw6k?=", "café"),
            ("=?utf-8?b?A?=", "=?utf-8?b?A?="),
            ("=?iso-8859-1?q?caf=E9?= =?utf-8?q?=E2=82=AC?=", "café€"),
            ("=?utf-8?q?caf=C3?==?utf-8?q?=A9?=", "café"),
            ("=?utf-8?q?café?=", "caf\u{FFFD}"),
            ("=?utf-8?q?€?=", "\\u20ac"),
            ("=?utf-8?q?a?==?utf-8?q?_?==?utf-8?q?b?=", "a b"),
            ("=?utf-8?q?a\rb?=", "=?utf-8?q?a b?="),
            ("=?utf-8*en?q?a?=", "=?utf-8*en?q?a?="),
            ("=?x-unknown?q??=", ""),
            ("=?utf-8?q?a?= x =?utf-8?q?b?=", "a x b"),
            ("x=?utf-8?q?a?=", "xa"),
            ("=?UTF-8?B?w6k=?==?ISO-8859-1?Q?=E9?=", "éé"),
            ("=?utf-8?q?a\u{2028}b?= =?utf-8?q?c?=", "=?utf-8?q?a b?= c"),
        ] {
            assert_eq!(preprocess_string(input), output, "{input:?}");
        }
    }

    #[test]
    fn a2b_base64_follows_cpython_315() {
        for (input, output) in [
            (&b"YQ=="[..], Some(&b"a"[..])),
            (b"YQ", None),
            (b"YQ=", None),
            (b"YQ===", Some(b"a")),
            (b"Y", None),
            (b"YW=Jj", Some(b"abc")),
            (b"YQ==YQ==", Some(b"a\x06\x10")),
            (b"YWJ==x", Some(b"abq")),
            (b"YQ=x=", Some(b"a\x0c")),
            (b"YQ=\n=", Some(b"a")),
            (b"==", Some(b"")),
            (b"", Some(b"")),
        ] {
            assert_eq!(
                a2b_base64(input).as_deref(),
                output,
                "{:?}",
                String::from_utf8_lossy(input)
            );
        }
    }

    #[test]
    fn splitlines_breaks_where_python_does() {
        let text = "a\u{B}b\u{C}c\u{1C}d\u{1D}e\u{1E}f\u{85}g\u{2028}h\u{2029}i\r\nj\rk\nl\n";
        assert_eq!(
            py_splitlines(text),
            ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]
        );
        assert!(py_splitlines("").is_empty());
        assert_eq!(py_splitlines("\n"), [""]);
    }

    #[test]
    fn remove_non_graphic_keeps_text_and_whitespace_and_drops_the_rest() {
        let kept = "Café 中文 🙂\n\r\t \u{a0}\u{2028}\u{2029}¶€\u{301}";
        // Controls, soft hyphen, zero-width space, BOM, private use, unassigned.
        let dropped = "\x00\x07\x1b\x7f\u{85}\u{ad}\u{200b}\u{feff}\u{e000}\u{f0000}\u{10ffff}";

        assert!(matches!(remove_non_graphic(kept), Cow::Borrowed(_)));
        let mixed = format!("{dropped}{}{dropped}{}{dropped}", &kept[..6], &kept[6..]);
        assert_eq!(remove_non_graphic(&mixed), kept);
        assert_eq!(remove_non_graphic(dropped), "");
        assert!(is_graphic('\n'));
    }

    #[test]
    fn split_helpers_cover_empty_and_duplicate_spans() {
        let named = Pattern::from_python(r"(?P<name>Jane)");
        let missing = Pattern::from_python(r"(?P<name>Missing)");
        let repeated = Pattern::from_python(r"^(a)");

        assert_eq!(
            &find_named_matches(&named, "Jane").expect("match")["name"],
            "Jane"
        );
        assert!(find_named_matches(&missing, "Jane").is_none());
        assert_eq!(
            split_with_regexp(&Pattern::from_python("z"), "abc"),
            ["abc"]
        );
        assert_eq!(split_with_regexp(&repeated, "abc"), ["", "a", "bc"]);
    }
}
