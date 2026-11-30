//! `bytes.decode(charset, errors="replace")` as CPython does it.
//!
//! A charset label resolves the way `codecs.lookup()` resolves it, through the alias table
//! copied from CPython ([`crate::tables`]). Single-byte codecs decode with CPython's own tables.
//! ISO-2022-JP decodes with a port of CPython's decoder. The other CJK codecs decode with the
//! WHATWG encoding of the same family (`encoding_rs`), which can differ from CPython's codec on
//! bytes outside the standard's repertoire. `hz`, `iso2022_kr`, `johab`, `idna`, `punycode` and
//! the escape codecs read as an unknown charset.

use std::borrow::Cow;

use encoding_rs::Encoding;

use crate::tables::{CODEC_ALIASES, CODEC_MODULES, JIS_X_0208};

const REPLACEMENT: char = char::REPLACEMENT_CHARACTER;

/// How a codec turns bytes into text.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Codec {
    Ascii,
    Latin1,
    Utf7,
    Utf8,
    /// UTF-8 without a leading byte order mark.
    Utf8Sig,
    /// UTF-16 in the order its byte order mark gives, little-endian without one.
    Utf16,
    Utf16Be,
    Utf16Le,
    /// UTF-32 in the order its byte order mark gives, little-endian without one.
    Utf32,
    Utf32Be,
    Utf32Le,
    /// The character of each byte; U+FFFE where the codec has none.
    SingleByte(&'static [u16; 256]),
    /// ISO-2022-JP: ASCII, JIS X 0201 Roman and JIS X 0208.
    Iso2022Jp,
    MultiByte(&'static Encoding),
    /// A text codec of CPython this crate cannot decode with.
    Unsupported,
}

/// `bytes.decode(label, errors="replace")`, or `None` where Python raises because the charset
/// is unknown, not a text encoding, or unsupported here. Like CPython, empty bytes decode to ""
/// whatever the charset is: the codec is never looked up.
pub(crate) fn decode<'b>(label: &str, bytes: &'b [u8]) -> Option<Cow<'b, str>> {
    if bytes.is_empty() {
        return Some(Cow::Borrowed(""));
    }
    lookup(label).map(|codec| codec.decode(bytes))
}

/// The codec `codecs.lookup(label)` finds, or `None` where Python raises `LookupError` (an
/// unknown label, a codec that is not a text encoding) or where the codec is unsupported.
pub(crate) fn lookup(label: &str) -> Option<Codec> {
    let normalized = normalize(label);
    let alias = alias(&normalized).or_else(|| alias(&normalized.replace('.', "_")));
    // encodings.search_function(): the aliased module first, then the label itself, and the
    // first module that imports is the answer.
    for module in alias.into_iter().chain([normalized.as_str()]) {
        if module.is_empty() || module.contains('.') {
            continue;
        }
        if let Ok(index) = CODEC_MODULES.binary_search_by(|(name, _)| (*name).cmp(module)) {
            return match CODEC_MODULES[index].1 {
                Some(Codec::Unsupported) | None => None,
                codec => codec,
            };
        }
    }
    None
}

fn alias(normalized: &str) -> Option<&'static str> {
    CODEC_ALIASES
        .binary_search_by(|(alias, _)| (*alias).cmp(normalized))
        .ok()
        .map(|index| CODEC_ALIASES[index].1)
}

/// CPython's `_Py_normalize_encoding()`: ASCII letters, digits and dots, lowercased, with each
/// run of anything else between two of them as one underscore.
fn normalize(label: &str) -> String {
    let mut normalized = String::with_capacity(label.len());
    let mut punctuation = false;
    for byte in label.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'.' {
            if punctuation && !normalized.is_empty() {
                normalized.push('_');
            }
            punctuation = false;
            normalized.push(char::from(byte.to_ascii_lowercase()));
        } else {
            punctuation = true;
        }
    }
    normalized
}

/// Where a decoder writes its text, and what it does with the bytes of each error.
struct Output {
    /// UTF-8, and in escape mode the raw bytes of each error.
    bytes: Vec<u8>,
    escape: bool,
    /// Escape mode met an error with a byte under 0x80, which `surrogateescape` cannot hold.
    failed: bool,
}

impl Output {
    fn new(capacity: usize, escape: bool) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            escape,
            failed: false,
        }
    }

    fn push(&mut self, c: char) {
        let mut buffer = [0; 4];
        self.bytes
            .extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
    }

    /// The error handler: `replace` writes U+FFFD, `surrogateescape` keeps the bytes.
    fn error(&mut self, bytes: &[u8]) {
        if !self.escape {
            self.push(REPLACEMENT);
        } else if bytes.iter().all(|&byte| byte >= 0x80) {
            self.bytes.extend_from_slice(bytes);
        } else {
            self.failed = true;
        }
    }
}

impl Codec {
    /// `bytes.decode(codec, errors="replace")`.
    pub(crate) fn decode(self, bytes: &[u8]) -> Cow<'_, str> {
        match self {
            Codec::Utf8 => String::from_utf8_lossy(bytes),
            Codec::Ascii if bytes.is_ascii() => String::from_utf8_lossy(bytes),
            Codec::MultiByte(encoding) => encoding.decode_without_bom_handling(bytes).0,
            _ => {
                let mut output = Output::new(bytes.len(), false);
                self.decode_into(bytes, &mut output);
                Cow::Owned(String::from_utf8(output.bytes).expect("replace mode writes UTF-8"))
            }
        }
    }

    /// `bytes.decode(codec, errors="surrogateescape")` as the bytes Python's
    /// `encode("utf-8", "surrogateescape")` gives back: UTF-8 text, with the raw bytes of each
    /// error in place. `None` where Python raises (an error with a byte under 0x80).
    pub(crate) fn decode_escaping(self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut output = Output::new(bytes.len(), true);
        self.decode_into(bytes, &mut output);
        (!output.failed).then_some(output.bytes)
    }

    fn decode_into(self, bytes: &[u8], output: &mut Output) {
        match self {
            Codec::Ascii => {
                for &byte in bytes {
                    if byte.is_ascii() {
                        output.push(char::from(byte))
                    } else {
                        output.error(&[byte])
                    }
                }
            }
            Codec::Latin1 => bytes.iter().for_each(|&byte| output.push(char::from(byte))),
            Codec::Utf7 => decode_utf7(bytes, output),
            Codec::Utf8 => decode_utf8(bytes, output),
            Codec::Utf8Sig => {
                decode_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes), output)
            }
            Codec::Utf16 => match bytes {
                [0xFE, 0xFF, rest @ ..] => decode_utf16(rest, u16::from_be_bytes, output),
                [0xFF, 0xFE, rest @ ..] => decode_utf16(rest, u16::from_le_bytes, output),
                _ => decode_utf16(bytes, u16::from_le_bytes, output),
            },
            Codec::Utf16Be => decode_utf16(bytes, u16::from_be_bytes, output),
            Codec::Utf16Le => decode_utf16(bytes, u16::from_le_bytes, output),
            Codec::Utf32 => match bytes {
                [0x00, 0x00, 0xFE, 0xFF, rest @ ..] => {
                    decode_utf32(rest, u32::from_be_bytes, output)
                }
                [0xFF, 0xFE, 0x00, 0x00, rest @ ..] => {
                    decode_utf32(rest, u32::from_le_bytes, output)
                }
                _ => decode_utf32(bytes, u32::from_le_bytes, output),
            },
            Codec::Utf32Be => decode_utf32(bytes, u32::from_be_bytes, output),
            Codec::Utf32Le => decode_utf32(bytes, u32::from_le_bytes, output),
            Codec::SingleByte(table) => {
                for &byte in bytes {
                    match char::from_u32(table[usize::from(byte)].into())
                        .filter(|&c| c != '\u{FFFE}')
                    {
                        Some(c) => output.push(c),
                        None => output.error(&[byte]),
                    }
                }
            }
            Codec::Iso2022Jp => decode_iso2022_jp(bytes, output),
            Codec::MultiByte(encoding) => decode_multi_byte(encoding, bytes, output),
            Codec::Unsupported => unreachable!("lookup() never returns an unsupported codec"),
        }
    }
}

/// UTF-8: each maximal invalid subpart is one error, as in CPython.
fn decode_utf8(bytes: &[u8], output: &mut Output) {
    for chunk in bytes.utf8_chunks() {
        output.bytes.extend_from_slice(chunk.valid().as_bytes());
        if !chunk.invalid().is_empty() {
            output.error(chunk.invalid());
        }
    }
}

/// A WHATWG decoder, its malformed sequences as the errors.
fn decode_multi_byte(encoding: &'static Encoding, bytes: &[u8], output: &mut Output) {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(bytes.len() * 3);
    let mut read_total = 0;
    loop {
        let (result, read) =
            decoder.decode_to_string_without_replacement(&bytes[read_total..], &mut text, true);
        read_total += read;
        output.bytes.extend_from_slice(text.as_bytes());
        text.clear();
        match result {
            encoding_rs::DecoderResult::InputEmpty => return,
            encoding_rs::DecoderResult::OutputFull => text.reserve(bytes.len() + 16),
            encoding_rs::DecoderResult::Malformed(length, after) => {
                let end = read_total.saturating_sub(usize::from(after));
                output.error(&bytes[end.saturating_sub(usize::from(length))..end]);
            }
        }
    }
}

/// CPython's UTF-7 decoder. Where CPython would keep a lone surrogate in the text, which a
/// Rust string cannot hold, this writes U+FFFD.
fn decode_utf7(bytes: &[u8], output: &mut Output) {
    fn base64_value(byte: u8) -> Option<u32> {
        Some(u32::from(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    }
    let direct = |byte: u8| byte.is_ascii() && byte != b'+';
    let (mut in_shift, mut bits, mut buffer, mut surrogate) = (false, 0u32, 0u32, None::<u32>);
    // Where the current shift sequence starts: its errors run from there.
    let mut shift_start = 0;
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if in_shift {
            if let Some(value) = base64_value(byte) {
                buffer = (buffer << 6) | value;
                bits += 6;
                index += 1;
                if bits >= 16 {
                    let unit = buffer >> (bits - 16);
                    bits -= 16;
                    buffer &= (1 << bits) - 1;
                    if let Some(high) = surrogate.take() {
                        if (0xDC00..=0xDFFF).contains(&unit) {
                            let code = 0x10000 + ((high - 0xD800) << 10) + (unit - 0xDC00);
                            output.push(
                                char::from_u32(code).expect("a surrogate pair is a character"),
                            );
                            continue;
                        }
                        output.push(REPLACEMENT);
                    }
                    if (0xD800..=0xDBFF).contains(&unit) {
                        surrogate = Some(unit);
                    } else {
                        output.push(char::from_u32(unit).unwrap_or(REPLACEMENT));
                    }
                }
                continue;
            }
            // Leaving the base64 section.
            in_shift = false;
            if bits >= 6 || (bits > 0 && buffer != 0) {
                index += 1;
                output.error(&bytes[shift_start..index]);
                continue;
            }
            if surrogate.take().is_some() && direct(byte) {
                output.push(REPLACEMENT);
            }
            // "-" ends the section; any other byte is read on its own.
            if byte == b'-' {
                index += 1;
            }
        } else if byte == b'+' {
            shift_start = index;
            index += 1;
            match bytes.get(index) {
                Some(b'-') => {
                    index += 1;
                    output.push('+');
                }
                Some(&next) if base64_value(next).is_none() => {
                    index += 1;
                    output.error(&bytes[shift_start..index]);
                }
                _ => (in_shift, bits, buffer, surrogate) = (true, 0, 0, None),
            }
        } else {
            index += 1;
            if direct(byte) {
                output.push(char::from(byte))
            } else {
                output.error(&[byte])
            }
        }
    }
    if in_shift && (surrogate.is_some() || bits >= 6 || (bits > 0 && buffer != 0)) {
        output.error(&bytes[shift_start..]);
    }
}

/// CPython's `iso2022_jp` decoder (`_codecs_iso2022.c`).
///
/// An unknown designation is an error over its escape sequence, an unmapped pair over its two
/// bytes, a byte past 0x7F over itself, and an escape sequence or pair cut off by the end over
/// the rest of the data. An escape that starts no designation is written out, and so is what
/// follows it, byte by byte, up to the next letter or "@".
fn decode_iso2022_jp(bytes: &[u8], output: &mut Output) {
    #[derive(Clone, Copy, PartialEq)]
    enum Set {
        Ascii,
        Roman,
        Jis0208,
    }
    const ESC: u8 = 0x1B;
    let is_escape_end = |byte: u8| byte.is_ascii_uppercase() || byte == b'@';
    let mut g0 = Set::Ascii;
    let mut escape_throughout = false;
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if escape_throughout {
            output.push(char::from(byte));
            index += 1;
            escape_throughout = !is_escape_end(byte);
            continue;
        }
        if byte == ESC {
            if bytes.get(index + 1).is_none() {
                output.error(&bytes[index..]);
                return;
            }
            if !matches!(bytes[index + 1], b'(' | b')' | b'$' | b'.' | b'&') {
                output.push('\u{1B}');
                escape_throughout = true;
                index += 1;
                continue;
            }
            // The escape sequence ends on a letter or "@", within 16 bytes; "&@" is a prefix.
            let mut length = None;
            let mut at = 1;
            while at < 16 {
                let Some(&next) = bytes.get(index + at) else {
                    break;
                };
                if is_escape_end(next) {
                    length = Some(at + 1);
                    break;
                }
                if next == b'&' && bytes.get(index + at + 1) == Some(&b'@') {
                    at += 2;
                }
                at += 1;
            }
            let sequence = &bytes[index..];
            let designation = match length {
                // Cut off by the end of the data.
                None if index + at >= bytes.len() && at < 16 => {
                    output.error(sequence);
                    return;
                }
                None => Err(1),
                Some(3) => match (sequence[1], sequence[2]) {
                    (b'$', b'@' | b'B') => Ok(Some(Set::Jis0208)),
                    (b'(', b'B') => Ok(Some(Set::Ascii)),
                    (b'(', b'J') => Ok(Some(Set::Roman)),
                    // G1, which ISO-2022-JP never shifts to.
                    (b')', b'B' | b'J') => Ok(None),
                    _ => Err(3),
                },
                Some(4) => match (sequence[1], sequence[2], sequence[3]) {
                    (b'$', b'(', b'@' | b'B') => Ok(Some(Set::Jis0208)),
                    (b'$', b')', b'@' | b'B') => Ok(None),
                    _ => Err(4),
                },
                Some(6) if sequence[3..6] == [ESC, b'$', b'B'] => Ok(Some(Set::Jis0208)),
                Some(length) => Err(length),
            };
            match designation {
                Ok(set) => {
                    g0 = set.unwrap_or(g0);
                    index += length.expect("a designation has a length");
                }
                Err(skipped) => {
                    output.error(&sequence[..skipped]);
                    index += skipped;
                }
            }
            continue;
        }
        match (byte, g0) {
            (0x80.., _) => {
                output.error(&[byte]);
                index += 1;
            }
            (..0x20, _) | (_, Set::Ascii) => {
                output.push(char::from(byte));
                index += 1;
            }
            (_, Set::Roman) => {
                output.push(match byte {
                    0x5C => '¥',
                    0x7E => '‾',
                    _ => char::from(byte),
                });
                index += 1;
            }
            (_, Set::Jis0208) => {
                let Some(&cell) = bytes.get(index + 1) else {
                    output.error(&bytes[index..]);
                    return;
                };
                let in_range = |byte: u8| (0x21..=0x7E).contains(&byte);
                let code = if in_range(byte) && in_range(cell) {
                    JIS_X_0208[usize::from(byte - 0x21) * 94 + usize::from(cell - 0x21)]
                } else {
                    0
                };
                match char::from_u32(code.into()).filter(|_| code != 0) {
                    Some(c) => output.push(c),
                    None => output.error(&bytes[index..index + 2]),
                }
                index += 2;
            }
        }
    }
}

/// CPython's UTF-16 decoder: an unpaired surrogate is an error over its two bytes, and an odd
/// last byte (with a high surrogate before it) an error over what is left.
fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16, output: &mut Output) {
    let mut index = 0;
    while index + 2 <= bytes.len() {
        let first = unit([bytes[index], bytes[index + 1]]);
        match first {
            0xD800..=0xDBFF => {
                if index + 4 > bytes.len() {
                    // A high surrogate cut off by the end of the data.
                    output.error(&bytes[index..]);
                    return;
                }
                let second = unit([bytes[index + 2], bytes[index + 3]]);
                if (0xDC00..=0xDFFF).contains(&second) {
                    let code = 0x10000
                        + ((u32::from(first) - 0xD800) << 10)
                        + (u32::from(second) - 0xDC00);
                    output.push(char::from_u32(code).expect("a surrogate pair is a character"));
                    index += 4;
                } else {
                    output.error(&bytes[index..index + 2]);
                    index += 2;
                }
            }
            0xDC00..=0xDFFF => {
                output.error(&bytes[index..index + 2]);
                index += 2;
            }
            _ => {
                output.push(char::from_u32(first.into()).expect("not a surrogate"));
                index += 2;
            }
        }
    }
    if index < bytes.len() {
        output.error(&bytes[index..]);
    }
}

/// CPython's UTF-32 decoder: a unit that is no character is an error over its four bytes, and
/// so are the last one to three bytes.
fn decode_utf32(bytes: &[u8], unit: fn([u8; 4]) -> u32, output: &mut Output) {
    let (quads, rest) = bytes.as_chunks::<4>();
    for quad in quads {
        match char::from_u32(unit(*quad)) {
            Some(c) => output.push(c),
            None => output.error(quad),
        }
    }
    if !rest.is_empty() {
        output.error(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(label: &str, bytes: &[u8]) -> Option<String> {
        super::decode(label, bytes).map(Cow::into_owned)
    }

    #[test]
    fn labels_resolve_as_codecs_lookup_does() {
        // Expected values from codecs.lookup() on CPython 3.15.
        for (label, bytes, text) in [
            ("UTF-8", &b"caf\xC3\xA9"[..], "café"),
            ("utf 8", b"a", "a"),
            (" utf-8 ", b"a", "a"),
            ("utf--8", b"a", "a"),
            ("UTF8", b"a", "a"),
            ("cp65001", b"a", "a"),
            ("Latin-1", b"\x80\xE9", "\u{80}é"),
            ("ISO_8859-1:1987", b"\xE9", "é"),
            ("iso8859.1", b"\xE9", "é"),
            ("8859", b"\xE9", "é"),
            ("us-ascii", b"a\xE9", "a\u{FFFD}"),
            ("windows-1252", b"\x80\x81", "€\u{FFFD}"),
            ("ks_c_5601-1987", b"\xB0\xA1", "가"),
            ("gb2312", b"\xC4\xE3", "你"),
        ] {
            assert_eq!(decode(label, bytes).as_deref(), Some(text), "{label}");
        }
        for label in [
            "x-unknown",
            "unknown-8bit",
            "utf-8*en",
            "base64",
            "rot13",
            "ascii.",
            ".utf8",
            "utf_8.",
            "hz",
            "idna",
            "undefined",
            "",
        ] {
            assert!(lookup(label).is_none(), "{label}");
            assert_eq!(decode(label, b"").as_deref(), Some(""), "{label}");
        }
    }

    #[test]
    fn utf16_and_utf32_follow_cpython() {
        // b"..".decode(codec, "replace") on CPython 3.15.
        assert_eq!(decode("utf-16", b"\xFF\xFEa\x00").as_deref(), Some("a"));
        assert_eq!(decode("utf-16", b"\xFE\xFF\x00a").as_deref(), Some("a"));
        assert_eq!(decode("utf-16", b"a\x00b").as_deref(), Some("a\u{FFFD}"));
        assert_eq!(
            decode("utf-16-le", b"\xFF\xFEa\x00").as_deref(),
            Some("\u{FEFF}a")
        );
        assert_eq!(
            decode("utf-16-le", b"\x00\xD8a\x00").as_deref(),
            Some("\u{FFFD}a")
        );
        assert_eq!(
            decode("utf-16-le", b"\x00\xDCa\x00").as_deref(),
            Some("\u{FFFD}a")
        );
        assert_eq!(decode("utf-16-le", b"=\xD8\x00\xDE").as_deref(), Some("😀"));
        assert_eq!(
            decode("utf-16-le", b"\x00\xD8").as_deref(),
            Some("\u{FFFD}")
        );
        assert_eq!(
            decode("utf-16-le", b"\x00\xD8a").as_deref(),
            Some("\u{FFFD}")
        );
        assert_eq!(
            decode("utf-16-le", b"\x00\xD8\x00\xD8\x00\xDC").as_deref(),
            Some("\u{FFFD}𐀀")
        );
        assert_eq!(
            decode("utf-32", b"\xFF\xFE\x00\x00a\x00\x00\x00").as_deref(),
            Some("a")
        );
        assert_eq!(
            decode("utf-32-be", b"\x00\x11\x00\x00a").as_deref(),
            Some("\u{FFFD}\u{FFFD}")
        );
        assert_eq!(
            decode("utf-32-le", b"\x00\xD8\x00\x00").as_deref(),
            Some("\u{FFFD}")
        );
        assert_eq!(
            decode("utf-32-le", b"a\x00\x00\x00b\x00").as_deref(),
            Some("a\u{FFFD}")
        );
        assert_eq!(decode("utf-8-sig", b"\xEF\xBB\xBFa").as_deref(), Some("a"));
    }

    #[test]
    fn utf8_and_utf7_replace_as_cpython_does() {
        for (bytes, text) in [
            (&b"\xF0\x80\x80"[..], "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (b"\xE2\x82", "\u{FFFD}"),
            (b"\xED\xA0\x80", "\u{FFFD}\u{FFFD}\u{FFFD}"),
            (b"\xC0\xAF", "\u{FFFD}\u{FFFD}"),
            (b"\xF4\x90\x80\x80", "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}"),
            (b"a\xFFb\xE2\x82\xACc\xE2", "a\u{FFFD}b€c\u{FFFD}"),
        ] {
            assert_eq!(decode("utf-8", bytes).as_deref(), Some(text));
        }
        for (bytes, text) in [
            (&b"+AGEAYgBj-"[..], "abc"),
            (b"a+ZeVnLIqe-", "a日本語"),
            (b"+AGE", "a"),
            (b"a+-b", "a+b"),
            (b"+AGF-", "a\u{FFFD}"),
            (b"a+!b", "a\u{FFFD}b"),
            (b"a+", "a"),
            (b"+2D3cAQ-", "🐁"),
            (b"\xE9", "\u{FFFD}"),
        ] {
            assert_eq!(decode("utf-7", bytes).as_deref(), Some(text));
        }
    }
}
