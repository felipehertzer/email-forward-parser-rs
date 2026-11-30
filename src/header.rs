//! Header values as CPython's email package (`policy.default`) reads them: `str()` of a
//! Subject (an unstructured header) and of a Date.

use std::sync::LazyLock;

use regex::Regex;

use crate::charset::{self, Codec};
use crate::regexs::is_py_space;
use crate::utils::a2b_base64;

/// `_header_value_parser.rfc2047_matcher`: text that holds an encoded word.
static RFC2047_MATCHER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"=\?[^?]*\?[qQbB]\?.*?\?=").expect("valid pattern"));

/// A header's raw value (what follows the colon, folding included) as `policy.default` hands
/// it to its header classes: the first line without its leading blanks, and no line breaks.
pub(crate) fn unfold(raw: &str) -> String {
    let (first, rest) = raw.split_at(raw.find('\n').map_or(raw.len(), |end| end + 1));
    let mut value = first.trim_start_matches([' ', '\t']).to_owned();
    value.push_str(rest);
    value.retain(|c| c != '\r' && c != '\n');
    value
}

/// `str()` of an unstructured header: its encoded words decoded by
/// `_header_value_parser.get_unstructured()`, and the bytes no charset decodes read as UTF-8
/// (`utils._sanitize()`), U+FFFD where they are not.
pub(crate) fn unstructured(raw: &str) -> String {
    String::from_utf8_lossy(&get_unstructured(&unfold(raw))).into_owned()
}

enum Token {
    /// Folding whitespace.
    Fws(String),
    /// Whitespace between two encoded words, which is no part of the text.
    EncodedWordFws,
    EncodedWord(Vec<u8>),
    Text(String),
}

/// `_header_value_parser.get_unstructured()`, rendered: UTF-8 text with the raw bytes Python
/// keeps as surrogate escapes.
fn get_unstructured(mut value: &str) -> Vec<u8> {
    let mut tokens: Vec<Token> = Vec::new();
    while !value.is_empty() {
        if value.starts_with([' ', '\t']) {
            // get_fws(): every leading whitespace character, not only blanks.
            let rest = value.trim_start_matches(is_py_space);
            tokens.push(Token::Fws(value[..value.len() - rest.len()].to_owned()));
            value = rest;
            continue;
        }
        let mut valid_encoded_word = true;
        if value.starts_with("=?") {
            match get_encoded_word(value) {
                Ok((decoded, rest)) => {
                    let after_whitespace = tokens
                        .last()
                        .is_none_or(|last| matches!(last, Token::Fws(_) | Token::EncodedWordFws));
                    let count = tokens.len();
                    if after_whitespace
                        && count > 1
                        && matches!(tokens[count - 2], Token::EncodedWord(_))
                    {
                        tokens[count - 1] = Token::EncodedWordFws;
                    }
                    tokens.push(Token::EncodedWord(decoded));
                    value = rest;
                    continue;
                }
                Err(EncodedWordError::Invalid) => valid_encoded_word = false,
                Err(EncodedWordError::NoEnd) => {}
            }
        }
        // The text up to the next blank, or up to an encoded word it holds.
        let split = value.find([' ', '\t']).unwrap_or(value.len());
        let (mut text, mut rest) = value.split_at(split);
        if valid_encoded_word && RFC2047_MATCHER.is_match(text) {
            (text, rest) =
                value.split_at(value.find("=?").expect("an encoded word starts with =?"));
        }
        tokens.push(Token::Text(text.to_owned()));
        value = rest;
    }
    let mut rendered = Vec::new();
    for token in tokens {
        match token {
            Token::Fws(text) | Token::Text(text) => rendered.extend_from_slice(text.as_bytes()),
            Token::EncodedWordFws => {}
            Token::EncodedWord(bytes) => rendered.extend_from_slice(&bytes),
        }
    }
    rendered
}

enum EncodedWordError {
    /// `HeaderParseError`: no "?=" ends the word; it is read as text.
    NoEnd,
    /// `_InvalidEwError`: the word does not decode; it is read as text, as is any encoded word
    /// in it.
    Invalid,
}

/// `_header_value_parser.get_encoded_word()`: the decoded word and the text after it.
fn get_encoded_word(value: &str) -> Result<(Vec<u8>, &str), EncodedWordError> {
    let (token, mut rest) = value[2..].split_once("?=").ok_or(EncodedWordError::NoEnd)?;
    let mut token = token.to_owned();
    // The "?" after the transfer encoding was followed by an escape ("=XX") of the text.
    let starts_with_hex =
        |text: &str| text.chars().take(2).filter(char::is_ascii_hexdigit).count() == 2;
    if rest.chars().count() > 1 && starts_with_hex(rest) && token.matches('?').count() < 2 {
        let (more, after) = rest.split_once("?=").unwrap_or((rest, ""));
        token = format!("{token}?={more}");
        rest = after;
    }
    let decoded = decode_encoded_word(&token).ok_or(EncodedWordError::Invalid)?;
    Ok((decoded, rest))
}

/// `_encoded_words.decode()` of "=?{token}?=": the text, as UTF-8 with the raw bytes of what
/// its charset does not decode. `None` where Python raises `ValueError` or `KeyError`.
fn decode_encoded_word(token: &str) -> Option<Vec<u8>> {
    let mut parts = token.split('?');
    let (Some(charset), Some(encoding), Some(text), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let charset = charset
        .split_once('*')
        .map_or(charset, |(charset, _language)| charset);
    if !text.is_ascii() {
        return None;
    }
    let bytes = match encoding.to_lowercase().as_str() {
        "q" => decode_q(text.as_bytes()),
        "b" => decode_b(text.as_bytes()),
        _ => return None,
    };
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    match charset::lookup(charset) {
        Some(codec) => codec.decode_escaping(&bytes),
        // An unknown charset: ASCII, the other bytes kept as they are.
        None => Codec::Ascii.decode_escaping(&bytes),
    }
}

/// `_encoded_words.decode_q()`: "_" is a space and "=XX" the byte 0xXX.
fn decode_q(text: &[u8]) -> Vec<u8> {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut bytes = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let byte = text[index];
        if byte == b'='
            && let (Some(&high), Some(&low)) = (text.get(index + 1), text.get(index + 2))
            && let (Some(high), Some(low)) = (hex(high), hex(low))
        {
            bytes.push(u8::try_from(high * 16 + low).expect("two hex digits"));
            index += 3;
            continue;
        }
        bytes.push(if byte == b'_' { b' ' } else { byte });
        index += 1;
    }
    bytes
}

/// `_encoded_words.decode_b()`: strict base64 with its padding fixed, else lenient base64
/// without and with padding added, else the text itself.
pub(crate) fn decode_b(text: &[u8]) -> Vec<u8> {
    let missing = (4 - text.len() % 4) % 4;
    let padded = [text, &b"==="[..missing]].concat();
    if is_canonical_base64(&padded) {
        return a2b_base64(&padded).expect("canonical base64 decodes");
    }
    a2b_base64(text)
        .or_else(|| a2b_base64(&[text, b"=="].concat()))
        .unwrap_or_else(|| text.to_vec())
}

/// What `base64.b64decode(validate=True)` accepts: whole quanta of the alphabet, the last
/// one optionally padded.
fn is_canonical_base64(data: &[u8]) -> bool {
    let alphabet = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'+' || *byte == b'/';
    if !data.len().is_multiple_of(4) {
        return false;
    }
    let body = data
        .strip_suffix(b"==")
        .or_else(|| data.strip_suffix(b"="))
        .unwrap_or(data);
    // "==" pads a quantum of two characters, "=" one of three.
    body.iter().all(alphabet)
        && (data.len() - body.len() == 0 || body.len() % 4 == 4 - (data.len() - body.len()))
}

/// `str()` of a Date header: `email.utils.format_datetime()` of the date
/// `parsedate_to_datetime()` reads, or the value as written when it reads none.
pub(crate) fn date(raw: &str) -> String {
    let value = unfold(raw);
    match parse_date(&value) {
        Some(date) => date.format(),
        None => value,
    }
}

/// A date and time, with its offset from UTC in seconds (`None` for "-0000", a time whose
/// zone is unknown).
#[derive(Debug, PartialEq)]
struct Date {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    offset: Option<i64>,
}

impl Date {
    /// `email.utils.format_datetime()`.
    fn format(&self) -> String {
        const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let zone = match self.offset {
            None => "-0000".to_owned(),
            Some(offset) => {
                let sign = if offset < 0 { '-' } else { '+' };
                let minutes = offset.abs() / 60;
                format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
            }
        };
        let weekday =
            usize::try_from((days_from_civil(self.year, self.month, self.day) + 3).rem_euclid(7))
                .expect("a weekday is 0..7");
        let month = MONTHS[usize::try_from(self.month - 1).expect("a month is 1..=12")];
        format!(
            "{}, {:02} {month} {:04} {:02}:{:02}:{:02} {zone}",
            DAYS[weekday], self.day, self.year, self.hour, self.minute, self.second
        )
    }
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Python's `int()` of a string: an optional sign and ASCII digits, which may be separated by
/// single underscores. (Python also reads digits of other scripts; a date with them is kept
/// as written here.)
fn py_int(text: &str) -> Option<i64> {
    let text = text.trim_matches(is_py_space);
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i64 = 0;
    for byte in digits.bytes().filter(|&byte| byte != b'_') {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
    }
    Some(if negative { -value } else { value })
}

/// `email.utils.parsedate_to_datetime()`: `_parseaddr._parsedate_tz()`, then the checks
/// `datetime` makes.
fn parse_date(data: &str) -> Option<Date> {
    const MONTH_NAMES: [&str; 24] = [
        "jan",
        "feb",
        "mar",
        "apr",
        "may",
        "jun",
        "jul",
        "aug",
        "sep",
        "oct",
        "nov",
        "dec",
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    const ZONES: [(&str, i64); 14] = [
        ("UT", 0),
        ("UTC", 0),
        ("GMT", 0),
        ("Z", 0),
        ("AST", -400),
        ("ADT", -300),
        ("EST", -500),
        ("EDT", -400),
        ("CST", -600),
        ("CDT", -500),
        ("MST", -700),
        ("MDT", -600),
        ("PST", -800),
        ("PDT", -700),
    ];
    let mut data: Vec<String> = data
        .split(is_py_space)
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    if data.is_empty() {
        return None;
    }
    // The space after the comma after the day name is optional.
    if data[0].ends_with(',') || DAY_NAMES.contains(&data[0].to_lowercase().as_str()) {
        data.remove(0);
    } else if let Some(comma) = data[0].rfind(',') {
        data[0] = data[0][comma + 1..].to_owned();
    }
    if data.len() == 3 {
        // RFC 850 date, deprecated.
        let parts: Vec<String> = data[0].split('-').map(str::to_owned).collect();
        if parts.len() == 3 {
            data = parts.into_iter().chain(data[1..].iter().cloned()).collect();
        }
    }
    if data.len() == 4 {
        let zone_start = data[3].find('+').or_else(|| data[3].find('-'));
        match zone_start {
            Some(start) if start > 0 => {
                let time = data[3][..start].to_owned();
                let zone = data[3][start..].to_owned();
                data.truncate(3);
                data.extend([time, zone]);
            }
            _ => data.push(String::new()),
        }
    }
    if data.len() < 5 {
        return None;
    }
    data.truncate(5);
    let [mut day, mut month, mut year, mut time, mut zone] = <[String; 5]>::try_from(data).ok()?;
    if day.is_empty() || month.is_empty() || year.is_empty() {
        return None;
    }
    month = month.to_lowercase();
    if !MONTH_NAMES.contains(&month.as_str()) {
        (day, month) = (month, day.to_lowercase());
        if !MONTH_NAMES.contains(&month.as_str()) {
            return None;
        }
    }
    let month_index = MONTH_NAMES
        .iter()
        .position(|name| *name == month)
        .expect("a month name");
    let month = i64::try_from(month_index % 12 + 1).expect("1..=12");
    if day.ends_with(',') {
        day.pop();
    }
    if year.find(':').is_some_and(|colon| colon > 0) {
        std::mem::swap(&mut year, &mut time);
    }
    if year.ends_with(',') {
        year.pop();
        if year.is_empty() {
            return None;
        }
    }
    if !year.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        std::mem::swap(&mut year, &mut zone);
    }
    if time.ends_with(',') {
        time.pop();
    }
    let mut fields: Vec<&str> = time.split(':').collect();
    if fields.len() == 1 && time.contains('.') {
        // Some mailers separate the time with dots.
        fields = time.split('.').collect();
        if !(2..=3).contains(&fields.len()) {
            return None;
        }
    } else if !(2..=3).contains(&fields.len()) {
        return None;
    }
    let mut year = py_int(&year)?;
    let day = py_int(&day)?;
    let hour = py_int(fields[0])?;
    let minute = py_int(fields[1])?;
    let second = fields.get(2).map_or(Some(0), |second| py_int(second))?;
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let zone = zone.to_uppercase();
    let mut offset = match ZONES.iter().find(|(name, _)| *name == zone) {
        Some(&(_, offset)) => Some(offset),
        None => py_int(&zone),
    };
    if offset == Some(0) && zone.starts_with('-') {
        offset = None;
    }
    let offset = match offset {
        Some(0) | None => offset,
        Some(offset) => {
            let sign = offset.signum();
            let offset = offset.abs();
            Some(sign * ((offset / 100) * 3600 + (offset % 100) * 60))
        }
    };
    // datetime's own checks.
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let valid = (1..=9999).contains(&year)
        && (1..=days_in_month[usize::try_from(month - 1).expect("1..=12")]).contains(&day)
        && (0..24).contains(&hour)
        && (0..60).contains(&minute)
        && (0..60).contains(&second)
        && offset.is_none_or(|offset| offset.abs() < 86_400);
    valid.then_some(Date {
        year,
        month,
        day,
        hour,
        minute,
        second,
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_decode_as_policy_default_does() {
        // Expected values from str(message["Subject"]) on CPython 3.15.
        for (raw, text) in [
            (" =?utf-8?q?a?= =?utf-8?q?b?=", "ab"),
            (" x=?utf-8?q?a?=y", "xay"),
            (" =?utf-8?q?caf=FF?=", "caf\u{FFFD}"),
            (" =?x-unknown?q?caf=E9?=", "caf\u{FFFD}"),
            (" a  =?utf-8?q?b?=  c", "a  b  c"),
            (" =?utf-8?b?YQ?=", "a"),
            (" =?utf-8?q?a b?=", "a b"),
            (" =?utf-16?b?AGE=?=", "愀"),
            (" =?utf-8?q?a?==?utf-8?q?b?=", "ab"),
            (
                " =?UTF-8?B?nnDusSNdG92w6Fuw61fMjAxOF8wMy0xMzMyNTMzMTkzLnBkZg==?=",
                "nnDusSNdG92w6Fuw61fMjAxOF8wMy0xMzMyNTMzMTkzLnBkZg==",
            ),
            (" Fwd: =?ks_c_5601-1987?B?yLi/+LTU?=", "Fwd: 회원님"),
            (" =?utf-8?q?=41?=", "A"),
            (" folded\r\n  line", "folded  line"),
        ] {
            assert_eq!(unstructured(raw), text, "{raw:?}");
        }
    }

    #[test]
    fn dates_read_as_parsedate_to_datetime_does() {
        for (raw, text) in [
            (
                " Mon, 1 Jan 2024 12:00:00 +0000",
                "Mon, 01 Jan 2024 12:00:00 +0000",
            ),
            (
                " Wed, 15 Oct 2026 10:00:00 +1100",
                "Thu, 15 Oct 2026 10:00:00 +1100",
            ),
            (" 1 Jan 2024 12:00 GMT", "Mon, 01 Jan 2024 12:00:00 +0000"),
            (
                " Mon, 1 Jan 2024 12:00:00 -0000",
                "Mon, 01 Jan 2024 12:00:00 -0000",
            ),
            (
                " Mon, 1 Jan 2024 12:00:00",
                "Mon, 01 Jan 2024 12:00:00 -0000",
            ),
            (
                " Mon, 1 Jan 24 12.00.30 EST",
                "Mon, 01 Jan 2024 12:00:30 -0500",
            ),
            (
                " Mon, 1 Jan 2024 at 12:00 PM",
                "Mon, 1 Jan 2024 at 12:00 PM",
            ),
            (
                " Mon, 31 Feb 2024 12:00:00 +0000",
                "Mon, 31 Feb 2024 12:00:00 +0000",
            ),
            (
                " Monday, 01-Jan-24 12:00:00 +0530",
                "Mon, 01 Jan 2024 12:00:00 +0530",
            ),
        ] {
            assert_eq!(date(raw), text, "{raw:?}");
        }
    }
}
