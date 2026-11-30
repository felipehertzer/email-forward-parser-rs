//! The patterns of the Python package's `regexs.py`, written as Python wrote them.
//!
//! Each pattern is kept in Python's syntax, so this table and `regexs.py` stay comparable line
//! for line, and [`py_regex`] turns it into the `regex` crate's syntax with Python's meaning:
//!
//! - `\s` is Python's whitespace, which adds U+001C..U+001F to Unicode's.
//! - Under `(?i)`, a Latin `i` also matches `İ` and `ı`, as Python's case folding does.
//! - The `regex` crate has no lookbehind, so the three idioms the table uses are rewritten
//!   into forms that match the same text (see [`py_regex`]).

use std::sync::LazyLock;

use regex::Regex;

/// Python's `\s`: `str.isspace()`, which is Unicode's White_Space plus U+001C..U+001F.
const PY_SPACE: &str = r"\s\x1C-\x1F";

/// A pattern of one of the lists, with how its matches follow one another.
pub(crate) struct Pattern {
    pub(crate) regex: Regex,
    /// The Python pattern starts with `(?:(?<!\s)\s*)?`: a match takes the whitespace before
    /// its label only when no whitespace comes before that. See [`Pattern::captures_iter`].
    lax_prefix: bool,
}

impl Pattern {
    pub(crate) fn from_python(python: &str) -> Self {
        let (rust, lax_prefix) = py_regex(python);
        let regex = Regex::new(&rust).unwrap_or_else(|error| panic!("{python}: {error}"));
        Self { regex, lax_prefix }
    }

    /// The successive matches, as Python's `finditer()` and `sub()` find them.
    ///
    /// A lax pattern is `\s*Label` here. From the start of the text it matches where Python's
    /// `(?:(?<!\s)\s*)?Label` does. After a match that ends on whitespace, Python cannot take
    /// the whitespace that follows (the lookbehind sees the previous match's last character),
    /// so the search moves past it.
    pub(crate) fn captures_iter<'h>(
        &self,
        haystack: &'h str,
    ) -> impl Iterator<Item = regex::Captures<'h>> {
        let mut at = 0;
        std::iter::from_fn(move || {
            if self.lax_prefix && haystack[..at].chars().next_back().is_some_and(is_py_space) {
                at += haystack[at..]
                    .find(|c| !is_py_space(c))
                    .unwrap_or(haystack.len() - at);
            }
            let captures = self.regex.captures_at(haystack, at)?;
            let whole = captures.get(0).expect("group 0 always participates");
            // No pattern can match empty text, which Python would step over.
            debug_assert!(!whole.is_empty(), "{} matched empty text", self.regex);
            at = whole.end();
            Some(captures)
        })
    }

    /// Python's `regex.sub("", text)`.
    pub(crate) fn remove_all(&self, text: &str) -> String {
        let mut kept = String::with_capacity(text.len());
        let mut last = 0;
        for captures in self.captures_iter(text) {
            let whole = captures.get(0).expect("group 0 always participates");
            kept.push_str(&text[last..whole.start()]);
            last = whole.end();
        }
        kept.push_str(&text[last..]);
        kept
    }
}

/// Python's `str.isspace()` for one character.
pub(crate) fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1C}'..='\u{1F}').contains(&c)
}

/// Python's `str.strip()`.
pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

/// A Python pattern in the `regex` crate's syntax, and whether it starts with the lax prefix.
///
/// The lookbehinds of the table come in three idioms, rewritten to match the same text:
///
/// - `(?:(?<!\s)\s*)?Label` becomes `\s*Label`. Both match from the first whitespace before
///   the label, so a search finds the same match; [`Pattern::captures_iter`] handles a match
///   that follows another.
/// - `.+?(?<!\s)`, the shortest run of characters that ends on a non-space, becomes `.*?\S`,
///   which tries the same ends in the same order.
/// - `[^,;]+?(?<!\s)` becomes `[^,;]*?[^\s,;]` for the same reason.
fn py_regex(python: &str) -> (String, bool) {
    const LAX_PREFIX: &str = r"(?:(?<!\s)\s*)?";
    let lax_prefix = python.contains(LAX_PREFIX);
    let rewritten = python
        .replace(LAX_PREFIX, r"\s*")
        .replace(r".+?(?<!\s)", r".*?\S")
        .replace(r"[^,;]+?(?<!\s)", r"[^,;]*?[^\s,;]");
    assert!(
        !rewritten.contains("(?<"),
        "{python}: a lookbehind the rewrite does not know"
    );

    let ignore_case = rewritten.starts_with("(?") && {
        let flags = &rewritten[2..rewritten.find(')').unwrap_or(2)];
        flags.chars().all(|c| c.is_ascii_alphabetic()) && flags.contains('i')
    };
    let mut rust = String::with_capacity(rewritten.len() * 2);
    let mut chars = rewritten.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next().expect("a pattern does not end on a backslash") {
                's' if in_class => rust.push_str(PY_SPACE),
                's' => rust.push_str(&format!("[{PY_SPACE}]")),
                'S' => rust.push_str(&format!("[^{PY_SPACE}]")),
                escaped => {
                    rust.push('\\');
                    rust.push(escaped);
                }
            },
            '[' if in_class => rust.push_str(r"\["),
            '[' => {
                in_class = true;
                rust.push('[');
                if chars.peek() == Some(&'^') {
                    rust.push(chars.next().expect("peeked"));
                }
            }
            ']' if in_class => {
                in_class = false;
                rust.push(']');
            }
            // Set operators inside a class in the `regex` crate, plain characters in Python.
            '&' | '~' if in_class => {
                rust.push('\\');
                rust.push(c);
            }
            '(' if chars.peek() == Some(&'?') => {
                // Copy a group's opening as written: flags, `?:`, `?P<name>`.
                rust.push(c);
                while let Some(&next) = chars.peek() {
                    rust.push(next);
                    chars.next();
                    if matches!(next, ':' | ')' | '>') {
                        break;
                    }
                }
            }
            'i' | 'I' if ignore_case && !in_class => rust.push_str("[iIİı]"),
            _ => rust.push(c),
        }
    }
    (rust, lax_prefix)
}

/// A single pattern, compiled once.
fn py(python: &str) -> Regex {
    Pattern::from_python(python).regex
}

fn patterns(python: &[&str]) -> Vec<Pattern> {
    python
        .iter()
        .map(|pattern| Pattern::from_python(pattern))
        .collect()
}

pub(crate) const MAILBOX_SEPARATORS: [char; 2] = [',', ';'];

pub(crate) static QUOTE_LINE_BREAK_OPTIONAL: LazyLock<Regex> =
    LazyLock::new(|| py(r"(?m)^(>+)=20?$"));
pub(crate) static QUOTE_LINE_BREAK: LazyLock<Regex> = LazyLock::new(|| py(r"(?m)^(>+)\s?$"));
pub(crate) static QUOTE: LazyLock<Regex> = LazyLock::new(|| py(r"(?m)^(>+)\s?"));
pub(crate) static FOUR_SPACES: LazyLock<Regex> = LazyLock::new(|| py(r"(?m)^(\ {4})\s?"));
// CRLF or a lone CR. A lone CR left in the text would end up inside a parsed
// header value (".+" matches it) instead of ending the line.
pub(crate) static CARRIAGE_RETURN: LazyLock<Regex> = LazyLock::new(|| py(r"\r\n?"));
// U+FEFF. "\xFEFF" would be the two-digit escape \xFE followed by a literal "FF".
pub(crate) static BYTE_ORDER_MARK: LazyLock<Regex> = LazyLock::new(|| py(r"﻿"));
pub(crate) static TRAILING_NON_BREAKING_SPACE: LazyLock<Regex> = LazyLock::new(|| py(r"(?m)\xA0$"));
pub(crate) static NON_BREAKING_SPACE: LazyLock<Regex> = LazyLock::new(|| py(r"(?m)\xA0"));

pub(crate) static SUBJECT: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Outlook Live / 365 (cs, en, hr, hu, sk), Yahoo Mail (all locales)
        r"(?m)^Fw:(.*)",
        // Outlook Live / 365 (da), New Outlook 2019 (da)
        r"(?m)^VS:(.*)",
        // Outlook Live / 365 (de), New Outlook 2019 (de)
        r"(?m)^WG:(.*)",
        // Outlook Live / 365 (es), New Outlook 2019 (es)
        r"(?m)^RV:(.*)",
        // Outlook Live / 365 (fr), New Outlook 2019 (fr)
        r"(?m)^TR:(.*)",
        // Outlook Live / 365 (it), New Outlook 2019 (it)
        r"(?m)^I:(.*)",
        // Outlook Live / 365 (nl, pt), New Outlook 2019 (cs, en, hu, nl, pt, ru, sk), Outlook 2019 (all locales)
        r"(?m)^FW:(.*)",
        // Outlook Live / 365 (no)
        r"(?m)^Vs:(.*)",
        // Outlook Live / 365 (pl), New Outlook 2019 (pl)
        r"(?m)^PD:(.*)",
        // Outlook Live / 365 (pt-br), New Outlook 2019 (pt-br)
        r"(?m)^ENC:(.*)",
        // Outlook Live / 365 (ro)
        r"(?m)^Redir.:(.*)",
        // Outlook Live / 365 (sv), New Outlook 2019 (sv)
        r"(?m)^VB:(.*)",
        // New Outlook 2019 (fi)
        r"(?m)^VL:(.*)",
        // New Outlook 2019 (no)
        r"(?m)^Videresend:(.*)",
        // New Outlook 2019 (tr)
        r"(?m)^İLT:(.*)",
        // Gmail (all locales), Thunderbird (all locales), Missive (en)
        r"(?m)^Fwd:(.*)",
    ])
});

pub(crate) static SEPARATOR: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en)
        r"(?m)^(?:>\s*|[^\S\n]*)Begin forwarded message\s?:",
        // Apple Mail (cs)
        r"(?m)^(?:>\s*|[^\S\n]*)Začátek přeposílané zprávy\s?:",
        // Apple Mail (da)
        r"(?m)^(?:>\s*|[^\S\n]*)Start på videresendt besked\s?:",
        // Apple Mail (de)
        r"(?m)^(?:>\s*|[^\S\n]*)Anfang der weitergeleiteten Nachricht\s?:",
        // Apple Mail (es)
        r"(?m)^(?:>\s*|[^\S\n]*)Inicio del mensaje reenviado\s?:",
        // Apple Mail (fi)
        r"(?m)^(?:>\s*|[^\S\n]*)Välitetty viesti alkaa\s?:",
        // Apple Mail (fr)
        r"(?m)^(?:>\s*|[^\S\n]*)Début du message réexpédié\s?:",
        // Apple Mail iOS (fr)
        r"(?m)^(?:>\s*|[^\S\n]*)Début du message transféré\s?:",
        // Apple Mail (hr)
        r"(?m)^(?:>\s*|[^\S\n]*)Započni proslijeđenu poruku\s?:",
        // Apple Mail (hu)
        r"(?m)^(?:>\s*|[^\S\n]*)Továbbított levél kezdete\s?:",
        // Apple Mail (it)
        r"(?m)^(?:>\s*|[^\S\n]*)Inizio messaggio inoltrato\s?:",
        // Apple Mail (nl)
        r"(?m)^(?:>\s*|[^\S\n]*)Begin doorgestuurd bericht\s?:",
        // Apple Mail (no)
        r"(?m)^(?:>\s*|[^\S\n]*)Videresendt melding\s?:",
        // Apple Mail (pl)
        r"(?m)^(?:>\s*|[^\S\n]*)Początek przekazywanej wiadomości\s?:",
        // Apple Mail (pt)
        r"(?m)^(?:>\s*|[^\S\n]*)Início da mensagem reencaminhada\s?:",
        // Apple Mail (pt-br)
        r"(?m)^(?:>\s*|[^\S\n]*)Início da mensagem encaminhada\s?:",
        // Apple Mail (ro)
        r"(?m)^(?:>\s*|[^\S\n]*)Începe mesajul redirecționat\s?:",
        // Apple Mail (ro)
        r"(?m)^(?:>\s*|[^\S\n]*)Начало переадресованного сообщения\s?:",
        // Apple Mail (sk)
        r"(?m)^(?:>\s*|[^\S\n]*)Začiatok preposlanej správy\s?:",
        // Apple Mail (sv),
        r"(?m)^(?:>\s*|[^\S\n]*)Vidarebefordrat mejl\s?:",
        // Apple Mail (tr)
        r"(?m)^(?:>\s*|[^\S\n]*)İleti başlangıcı\s?:",
        // Apple Mail (uk)
        r"(?m)^(?:>\s*|[^\S\n]*)Початок листа, що пересилається\s?:",
        // Gmail (all locales), Missive (en), HubSpot (en)
        r"(?m)^[^\S\n]*-{8,10}\s*Forwarded message\s*-{8,10}\s*",
        // Outlook Live / 365 (all locales)
        r"(?m)^[^\S\n]*_{32}\s*$",
        // Outlook 2019 (cz)
        r"(?m)^\s?Dne\s?.+\,\s?.+(?:\n\s*)?[\[|<].+[\]|>]\s?napsal\(a\)\s?:",
        // Outlook 2019 (da)
        r#"(?m)^\s?D.\s?.+\s?skrev\s?\".+\"\s*[\[|<].+[\]|>]\s?:"#,
        // Outlook 2019 (de)
        r#"(?m)^\s?Am\s?.+\s?schrieb\s?\".+\"\s*[\[|<].+[\]|>]\s?:"#,
        // Outlook 2019 (en)
        r#"(?m)^\s?On\s?.+\,\s?\".+\"\s*[\[|<].+[\]|>]\s?wrote\s?:"#,
        // Outlook 2019 (es)
        r#"(?m)^\s?El\s?.+\,\s?\".+\"\s*[\[|<].+[\]|>]\s?escribió\s?:"#,
        // Outlook 2019 (fr)
        r"(?m)^\s?Le\s?.+\,\s?«.+»\s*[\[|<].+[\]|>]\s?a écrit\s?:",
        // Outlook 2019 (fi)
        r"(?m)^\s?.+(?:\n\s*)?[\[|<].+[\]|>]\s?kirjoitti\s?.+\s?:",
        // Outlook 2019 (hu)
        r"(?m)^\s?.+\s?időpontban\s?.+(?:\n\s*)?[\[|<|(].+[\]|>|)]\s?ezt írta\s?:",
        // Outlook 2019 (it)
        r#"(?m)^\s?Il giorno\s?.+\s?\".+\"\s*[\[|<].+[\]|>]\s?ha scritto\s?:"#,
        // Outlook 2019 (nl)
        r"(?m)^\s?Op\s?.+\s?heeft\s?.+(?:\n\s*)?[\[|<].+[\]|>]\s?geschreven\s?:",
        // Outlook 2019 (no)
        r"(?m)^\s?.+(?:\n\s*)?[\[|<].+[\]|>]\s?skrev følgende den\s?.+\s?:",
        // Outlook 2019 (pl)
        r"(?m)^\s?Dnia\s?.+\s?„.+”\s*[\[|<].+[\]|>]\s?napisał\s?:",
        // Outlook 2019 (pt)
        r#"(?m)^\s?Em\s?.+\,\s?\".+\"\s*[\[|<].+[\]|>]\s?escreveu\s?:"#,
        // Outlook 2019 (ru)
        r#"(?m)^\s?.+\s?пользователь\s?\".+\"\s*[\[|<].+[\]|>]\s?написал\s?:"#,
        // Outlook 2019 (sk)
        r"(?m)^\s?.+\s?používateľ\s?.+(?:\n\s*)?\([\[|<].+[\]|>]\)\s?napísal\s?:",
        // Outlook 2019 (sv)
        r#"(?m)^\s?Den\s?.+\s?skrev\s?\".+\"\s*[\[|<].+[\]|>]\s?följande\s?:"#,
        // Outlook 2019 (tr)
        r#"(?m)^\s?\".+\"\s*[\[|<].+[\]|>]\,\s?.+\s?tarihinde şunu yazdı\s?:"#,
        // Yahoo Mail (cs), Thunderbird (cs)
        r"(?m)^[^\S\n]*-{5,8} Přeposlaná zpráva -{5,8}\s*",
        // Yahoo Mail (da), Thunderbird (da)
        r"(?m)^[^\S\n]*-{5,8} Videresendt meddelelse -{5,8}\s*",
        // Yahoo Mail (de), Thunderbird (de), HubSpot (de)
        r"(?m)^[^\S\n]*-{5,10} Weitergeleitete Nachricht -{5,10}\s*",
        // Yahoo Mail (en), Thunderbird (en)
        r"(?m)^[^\S\n]*-{5,8} Forwarded Message -{5,8}\s*",
        // Yahoo Mail (es), Thunderbird (es), HubSpot (es)
        r"(?m)^[^\S\n]*-{5,10} Mensaje reenviado -{5,10}\s*",
        // Yahoo Mail (fi), HubSpot (fi)
        r"(?m)^[^\S\n]*-{5,10} Edelleenlähetetty viesti -{5,10}\s*",
        // Yahoo Mail (fr)
        r"(?m)^[^\S\n]*-{5} Message transmis -{5}\s*",
        // Yahoo Mail (hu), Thunderbird (hu)
        r"(?m)^[^\S\n]*-{5,8} Továbbított üzenet -{5,8}\s*",
        // Yahoo Mail (it), HubSpot (it)
        r"(?m)^[^\S\n]*-{5,10} Messaggio inoltrato -{5,10}\s*",
        // Yahoo Mail (nl), Thunderbird (nl), HubSpot (nl)
        r"(?m)^[^\S\n]*-{5,10} Doorgestuurd bericht -{5,10}\s*",
        // Yahoo Mail (no), Thunderbird (no)
        r"(?m)^[^\S\n]*-{5,8} Videresendt melding -{5,8}\s*",
        // Yahoo Mail (pl)
        r"(?m)^[^\S\n]*-{5} Przekazana wiadomość -{5}\s*",
        // Yahoo Mail (pt), Thunderbird (pt)
        r"(?m)^[^\S\n]*-{5,8} Mensagem reencaminhada -{5,8}\s*",
        // Yahoo Mail (pt-br), Thunderbird (pt-br), HubSpot (pt-br)
        r"(?m)^[^\S\n]*-{5,10} Mensagem encaminhada -{5,10}\s*",
        // Yahoo Mail (ro)
        r"(?m)^[^\S\n]*-{5,8} Mesaj redirecționat -{5,8}\s*",
        // Yahoo Mail (ru)
        r"(?m)^[^\S\n]*-{5} Пересылаемое сообщение -{5}\s*",
        // Yahoo Mail (sk)
        r"(?m)^[^\S\n]*-{5} Preposlaná správa -{5}\s*",
        // Yahoo Mail (sv), Thunderbird (sv), HubSpot (sv)
        r"(?m)^[^\S\n]*-{5,10} Vidarebefordrat meddelande -{5,10}\s*",
        // Yahoo Mail (tr)
        r"(?m)^[^\S\n]*-{5} İletilmiş Mesaj -{5}\s*",
        // Yahoo Mail (uk)
        r"(?m)^[^\S\n]*-{5} Перенаправлене повідомлення -{5}\s*",
        // Thunderbird (fi)
        r"(?m)^[^\S\n]*-{8} Välitetty viesti \/ Fwd.Msg -{8}\s*",
        // Thunderbird (fr), HubSpot (fr)
        r"(?m)^[^\S\n]*-{8,10} Message transféré -{8,10}\s*",
        // Thunderbird (hr)
        r"(?m)^[^\S\n]*-{8} Proslijeđena poruka -{8}\s*",
        // Thunderbird (it)
        r"(?m)^[^\S\n]*-{8} Messaggio Inoltrato -{8}\s*",
        // Thunderbird (pl)
        r"(?m)^[^\S\n]*-{3} Treść przekazanej wiadomości -{3}\s*",
        // Thunderbird (ru)
        r"(?m)^[^\S\n]*-{8} Перенаправленное сообщение -{8}\s*",
        // Thunderbird (sk)
        r"(?m)^[^\S\n]*-{8} Preposlaná správa --- Forwarded Message -{8}\s*",
        // Thunderbird (tr)
        r"(?m)^[^\S\n]*-{8} İletilen İleti -{8}\s*",
        // Thunderbird (uk)
        r"(?m)^[^\S\n]*-{8} Переслане повідомлення -{8}\s*",
        // HubSpot (ja)
        r"(?m)^[^\S\n]*-{9,10} メッセージを転送 -{9,10}\s*",
        // HubSpot (pl)
        r"(?m)^[^\S\n]*-{9,10} Wiadomość przesłana dalej -{9,10}\s*",
        // IONOS by 1 & 1 (en)
        r"(?m)^(?:>\s*|[^\S\n]*)-{10} Original Message -{10}\s*",
    ])
});

pub(crate) static SEPARATOR_WITH_INFORMATION: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Outlook 2019 (cz)
        r"(?m)^\s?Dne\s?(?P<date>.+)\,\s?(?P<from_name>.+)(?:\n\s*)?[\[|<](?P<from_address>.+)[\]|>]\s?napsal\(a\)\s?:",
        // Outlook 2019 (da)
        r#"(?m)^\s?D.\s?(?P<date>.+)\s?skrev\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?:"#,
        // Outlook 2019 (de)
        r#"(?m)^\s?Am\s?(?P<date>.+)\s?schrieb\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?:"#,
        // Outlook 2019 (en)
        r#"(?m)^\s?On\s?(?P<date>.+)\,\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?wrote\s?:"#,
        // Outlook 2019 (es)
        r#"(?m)^\s?El\s?(?P<date>.+)\,\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?escribió\s?:"#,
        // Outlook 2019 (fr)
        r"(?m)^\s?Le\s?(?P<date>.+)\,\s?«(?P<from_name>.+)»\s*[\[|<](?P<from_address>.+)[\]|>]\s?a écrit\s?:",
        // Outlook 2019 (fi)
        r"(?m)^\s?(?P<from_name>.+)(?:\n\s*)?[\[|<](?P<from_address>.+)[\]|>]\s?kirjoitti\s?(?P<date>.+)\s?:",
        // Outlook 2019 (hu)
        r"(?m)^\s?(?P<date>.+)\s?időpontban\s?(?P<from_name>.+)(?:\n\s*)?[\[|<|(](?P<from_address>.+)[\]|>|)]\s?ezt írta\s?:",
        // Outlook 2019 (it)
        r#"(?m)^\s?Il giorno\s?(?P<date>.+)\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?ha scritto\s?:"#,
        // Outlook 2019 (nl)
        r"(?m)^\s?Op\s?(?P<date>.+)\s?heeft\s?(?P<from_name>.+)(?:\n\s*)?[\[|<](?P<from_address>.+)[\]|>]\s?geschreven\s?:",
        // Outlook 2019 (no)
        r"(?m)^\s?(?P<from_name>.+)(?:\n\s*)?[\[|<](?P<from_address>.+)[\]|>]\s?skrev følgende den\s?(?P<date>.+)\s?:",
        // Outlook 2019 (pl)
        r"(?m)^\s?Dnia\s?(?P<date>.+)\s?„(?P<from_name>.+)”\s*[\[|<](?P<from_address>.+)[\]|>]\s?napisał\s?:",
        // Outlook 2019 (pt)
        r#"(?m)^\s?Em\s?(?P<date>.+)\,\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?escreveu\s?:"#,
        // Outlook 2019 (ru)
        r#"(?m)^\s?(?P<date>.+)\s?пользователь\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?написал\s?:"#,
        // Outlook 2019 (sk)
        r"(?m)^\s?(?P<date>.+)\s?používateľ\s?(?P<from_name>.+)(?:\n\s*)?\([\[|<](?P<from_address>.+)[\]|>]\)\s?napísal\s?:",
        // Outlook 2019 (sv)
        r#"(?m)^\s?Den\s?(?P<date>.+)\s?skrev\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\s?följande\s?:"#,
        // Outlook 2019 (tr)
        r#"(?m)^\s?\"(?P<from_name>.+)\"\s*[\[|<](?P<from_address>.+)[\]|>]\,\s?(?P<date>.+)\s?tarihinde şunu yazdı\s?:"#,
    ])
});

pub(crate) static ORIGINAL_SUBJECT: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en), Gmail (all locales), Outlook Live / 365 (all locales), New Outlook 2019 (en), Thunderbird (da, en), Missive (en), HubSpot (en)
        r"(?im)^\*?Subject\s?:\*?(.+)",
        // Apple Mail (cs), New Outlook 2019 (cs), Thunderbird (cs)
        r"(?im)^Předmět\s?:(.+)",
        // Apple Mail (da, no), New Outlook 2019 (da), Thunderbird (no)
        r"(?im)^Emne\s?:(.+)",
        // Apple Mail (de), New Outlook 2019 (de), Thunderbird (de), HubSpot (de)
        r"(?im)^Betreff\s?:(.+)",
        // Apple Mail (es), New Outlook 2019 (es), Thunderbird (es), HubSpot (es)
        r"(?im)^Asunto\s?:(.+)",
        // Apple Mail (fi), New Outlook 2019 (fi), Thunderbird (fi), HubSpot (fi)
        r"(?im)^Aihe\s?:(.+)",
        // Apple Mail (fr), New Outlook 2019 (fr), HubSpot (fr)
        r"(?im)^Objet\s?:(.+)",
        // Apple Mail (hr, sk), New Outlook 2019 (sk), Thunderbird (sk)
        r"(?im)^Predmet\s?:(.+)",
        // Apple Mail (hu), New Outlook 2019 (hu), Thunderbird (hu)
        r"(?im)^Tárgy\s?:(.+)",
        // Apple Mail (it), New Outlook 2019 (it), Thunderbird (it), HubSpot (it)
        r"(?im)^Oggetto\s?:(.+)",
        // Apple Mail (nl), New Outlook 2019 (nl), Thunderbird (nl), HubSpot (nl)
        r"(?im)^Onderwerp\s?:(.+)",
        // Apple Mail (pl), New Outlook 2019 (pl), Thunderbird (pl), HubSpot (pl)
        r"(?im)^Temat\s?:(.+)",
        // Apple Mail (pt, pt-br), New Outlook 2019 (pt, pt-br), Thunderbird (pt, pt-br), HubSpot (pt-br)
        r"(?im)^Assunto\s?:(.+)",
        // Apple Mail (ro), Thunderbird (ro)
        r"(?im)^Subiectul\s?:(.+)",
        // Apple Mail (ru, uk), New Outlook 2019 (ru), Thunderbird (ru, uk)
        r"(?im)^Тема\s?:(.+)",
        // Apple Mail (sv), New Outlook 2019 (sv), Thunderbird (sv), HubSpot (sv)
        r"(?im)^Ämne\s?:(.+)",
        // Apple Mail (tr), Thunderbird (tr)
        r"(?im)^Konu\s?:(.+)",
        // Thunderbird (fr)
        r"(?im)^Sujet\s?:(.+)",
        // Thunderbird (hr)
        r"(?im)^Naslov\s?:(.+)",
        // HubSpot (ja)
        r"(?im)^件名：(.+)",
    ])
});

pub(crate) static ORIGINAL_SUBJECT_LAX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Yahoo Mail (en)
        r"(?i)Subject\s?:(.+)",
        // Yahoo Mail (da, no)
        r"(?i)Emne\s?:(.+)",
        // Yahoo Mail (cs)
        r"(?i)Předmět\s?:(.+)",
        // Yahoo Mail (de)
        r"(?i)Betreff\s?:(.+)",
        // Yahoo Mail (es)
        r"(?i)Asunto\s?:(.+)",
        // Yahoo Mail (fi)
        r"(?i)Aihe\s?:(.+)",
        // Yahoo Mail (fr)
        r"(?i)Objet\s?:(.+)",
        // Yahoo Mail (hu)
        r"(?i)Tárgy\s?:(.+)",
        // Yahoo Mail (it)
        r"(?i)Oggetto\s?:(.+)",
        // Yahoo Mail (nl)
        r"(?i)Onderwerp\s?:(.+)",
        // Yahoo Mail (pt, pt-br)
        r"(?i)Assunto\s?:?(.+)",
        // Yahoo Mail (pl)
        r"(?i)Temat\s?:(.+)",
        // Yahoo Mail (ro)
        r"(?i)Subiect\s?:(.+)",
        // Yahoo Mail (ru, uk)
        r"(?i)Тема\s?:(.+)",
        // Yahoo Mail (sk)
        r"(?i)Predmet\s?:(.+)",
        // Yahoo Mail (sv)
        r"(?i)Ämne\s?:(.+)",
        // Yahoo Mail (tr)
        r"(?i)Konu\s?:(.+)",
    ])
});

// A line ending in "<" or "[" whose address continues on the next line (Gmail wraps long
// "From:" lines this way).
pub(crate) static WRAPPED_ADDRESS_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| py(r"([\[<])[ \t]*\r?\n[ \t]*"));

pub(crate) static ORIGINAL_FROM: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en), Outlook Live / 365 (all locales), New Outlook 2019 (en), Thunderbird (da, en), Missive (en), HubSpot (en)
        r"(?m)^((?:\*\s*|[^\S\n]*)From\s?:\*?(.+))$",
        // Apple Mail (cs, pl, sk), Gmail (cs, pl, sk), New Outlook 2019 (cs, pl, sk), Thunderbird (cs, sk), HubSpot (pl)
        r"(?m)^([^\S\n]*Od\s?:(.+))$",
        // Apple Mail (da, no), Gmail (da, no), New Outlook 2019 (da), Thunderbird (no)
        r"(?m)^([^\S\n]*Fra\s?:(.+))$",
        // Apple Mail (de), Gmail (de), New Outlook 2019 (de), Thunderbird (de), HubSpot (de)
        r"(?m)^([^\S\n]*Von\s?:(.+))$",
        // Apple Mail (es, fr, pt, pt-br), Gmail (es, fr, pt, pt-br), New Outlook 2019 (es, fr, pt, pt-br), Thunderbird (fr, pt, pt-br), HubSpot (es, fr, pt-br)
        r"(?m)^([^\S\n]*De\s?:(.+))$",
        // Apple Mail (fi), Gmail (fi), New Outlook 2019 (fi), Thunderbird (fi), HubSpot (fi)
        r"(?m)^([^\S\n]*Lähettäjä\s?:(.+))$",
        // Apple Mail (hr), Gmail (hr), Thunderbird (hr)
        r"(?m)^([^\S\n]*Šalje\s?:(.+))$",
        // Apple Mail (hu), Gmail (hu), New Outlook 2019 (fr), Thunderbird (hu)
        r"(?m)^([^\S\n]*Feladó\s?:(.+))$",
        // Apple Mail (it), Gmail (it), New Outlook 2019 (it), HubSpot (it)
        r"(?m)^([^\S\n]*Da\s?:(.+))$",
        // Apple Mail (nl), Gmail (nl), New Outlook 2019 (nl), Thunderbird (nl), HubSpot (nl)
        r"(?m)^([^\S\n]*Van\s?:(.+))$",
        // Apple Mail (ro)
        r"(?m)^([^\S\n]*Expeditorul\s?:(.+))$",
        // Apple Mail (ru)
        r"(?m)^([^\S\n]*Отправитель\s?:(.+))$",
        // Apple Mail (sv), Gmail (sv), New Outlook 2019 (sv), Thunderbird (sv), HubSpot (sv)
        r"(?m)^([^\S\n]*Från\s?:(.+))$",
        // Apple Mail (tr), Thunderbird (tr)
        r"(?m)^([^\S\n]*Kimden\s?:(.+))$",
        // Apple Mail (uk)
        r"(?m)^([^\S\n]*Від кого\s?:(.+))$",
        // Gmail (et)
        r"(?m)^([^\S\n]*Saatja\s?:(.+))$",
        // Gmail (ro)
        r"(?m)^([^\S\n]*De la\s?:(.+))$",
        // Gmail (tr)
        r"(?m)^([^\S\n]*Gönderen\s?:(.+))$",
        // Gmail (ru), New Outlook 2019 (ru), Thunderbird (ru)
        r"(?m)^([^\S\n]*От\s?:(.+))$",
        // Gmail (uk), Thunderbird (uk)
        r"(?m)^([^\S\n]*Від\s?:(.+))$",
        // Thunderbird (it)
        r"(?m)^([^\S\n]*Mittente\s?:(.+))$",
        // Thunderbird (pl)
        r"(?m)^([^\S\n]*Nadawca\s?:(.+))$",
        // Thunderbird (ro)
        r"(?m)^([^\S\n]*de la\s?:(.+))$",
        // HubSpot (ja)
        r"(?m)^([^\S\n]*送信元：(.+))$",
    ])
});

pub(crate) static ORIGINAL_FROM_LAX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Yahoo Mail (en)
        r"((?:(?<!\s)\s*)?From\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (cs, pl, sk)
        r"((?:(?<!\s)\s*)?Od\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (da, no)
        r"((?:(?<!\s)\s*)?Fra\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (de)
        r"((?:(?<!\s)\s*)?Von\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (es, fr, pt, pt-br)
        r"((?:(?<!\s)\s*)?De\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (fi)
        r"((?:(?<!\s)\s*)?Lähettäjä\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (hu)
        r"((?:(?<!\s)\s*)?Feladó\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (it)
        r"((?:(?<!\s)\s*)?Da\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (nl)
        r"((?:(?<!\s)\s*)?Van\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (ro)
        r"((?:(?<!\s)\s*)?De la\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (ru)
        r"((?:(?<!\s)\s*)?От\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (sv)
        r"((?:(?<!\s)\s*)?Från\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (tr)
        r"((?:(?<!\s)\s*)?Kimden\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
        // Yahoo Mail (uk)
        r"((?:(?<!\s)\s*)?Від\s?:([^\S\n]|.+?(?<!\s))\s*[\[|<](.+?)[\]|>])",
    ])
});

pub(crate) static ORIGINAL_TO: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en), Gmail (all locales), Outlook Live / 365 (all locales), Thunderbird (da, en), Missive (en), HubSpot (en)
        r"(?m)^(?:\*\s*|[^\S\n]*)To\s?:\*?(.+)$",
        // Apple Mail (cs), New Outlook 2019 (cs, sk), Thunderbird (cs)
        r"(?m)^[^\S\n]*Komu\s?:(.+)$",
        // Apple Mail (da, no), New Outlook 2019 (da), Thunderbird (no)
        r"(?m)^[^\S\n]*Til\s?:(.+)$",
        // Apple Mail (de), New Outlook 2019 (de), Thunderbird (de), HubSpot (de)
        r"(?m)^[^\S\n]*An\s?:(.+)$",
        // Apple Mail (es, pt, pt-br), New Outlook 2019 (es, pt, pt-br), Thunderbird (es, pt, pt-br), HubSpot (pt-br)
        r"(?m)^[^\S\n]*Para\s?:(.+)$",
        // Apple Mail (fi), New Outlook 2019 (fi), Thunderbird (fi), HubSpot (fi)
        r"(?m)^[^\S\n]*Vastaanottaja\s?:(.+)$",
        // Apple Mail (fr), New Outlook 2019 (fr), HubSpot (fr)
        r"(?m)^[^\S\n]*À\s?:(.+)$",
        // Apple Mail (hr), Thunderbird (hr)
        r"(?m)^[^\S\n]*Prima\s?:(.+)$",
        // Apple Mail (hu), New Outlook 2019 (hu), Thunderbird (hu)
        r"(?m)^[^\S\n]*Címzett\s?:(.+)$",
        // Apple Mail (it), New Outlook 2019 (it), Thunderbird (it), HubSpot (es, it)
        r"(?m)^[^\S\n]*A\s?:(.+)$",
        // Apple Mail (nl), New Outlook 2019 (nl), Thunderbird (nl), HubSpot (nl)
        r"(?m)^[^\S\n]*Aan\s?:(.+)$",
        // Apple Mail (pl), New Outlook 2019 (pl), HubSpot (pl)
        r"(?m)^[^\S\n]*Do\s?:(.+)$",
        // Apple Mail (ro)
        r"(?m)^[^\S\n]*Destinatarul\s?:(.+)$",
        // Apple Mail (ru, uk), New Outlook 2019 (ru), Thunderbird (ru, uk)
        r"(?m)^[^\S\n]*Кому\s?:(.+)$",
        // Apple Mail (sk), Thunderbird (sk)
        r"(?m)^[^\S\n]*Pre\s?:(.+)$",
        // Apple Mail (sv), New Outlook 2019 (sv), Thunderbird (sv)
        r"(?m)^[^\S\n]*Till\s?:(.+)$",
        // Apple Mail (tr), Thunderbird (tr)
        r"(?m)^[^\S\n]*Kime\s?:(.+)$",
        // Thunderbird (fr)
        r"(?m)^[^\S\n]*Pour\s?:(.+)$",
        // Thunderbird (pl)
        r"(?m)^[^\S\n]*Adresat\s?:(.+)$",
        // HubSpot (ja)
        r"(?m)^[^\S\n]*送信先：(.+)$",
    ])
});

pub(crate) static ORIGINAL_TO_LAX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Yahook Mail (en)
        r"(?m)(?:(?<!\s)\s*)?To\s?:(.+)$",
        // Yahook Mail (cs, sk)
        r"(?m)(?:(?<!\s)\s*)?Komu\s?:(.+)$",
        // Yahook Mail (da, no, sv)
        r"(?m)(?:(?<!\s)\s*)?Til\s?:(.+)$",
        // Yahook Mail (de)
        r"(?m)(?:(?<!\s)\s*)?An\s?:(.+)$",
        // Yahook Mail (es, pt, pt-br)
        r"(?m)(?:(?<!\s)\s*)?Para\s?:(.+)$",
        // Yahook Mail (fi)
        r"(?m)(?:(?<!\s)\s*)?Vastaanottaja\s?:(.+)$",
        // Yahook Mail (fr)
        r"(?m)(?:(?<!\s)\s*)?À\s?:(.+)$",
        // Yahook Mail (hu)
        r"(?m)(?:(?<!\s)\s*)?Címzett\s?:(.+)$",
        // Yahook Mail (it)
        r"(?m)(?:(?<!\s)\s*)?A\s?:(.+)$",
        // Yahook Mail (nl)
        r"(?m)(?:(?<!\s)\s*)?Aan\s?:(.+)$",
        // Yahook Mail (pl)
        r"(?m)(?:(?<!\s)\s*)?Do\s?:(.+)$",
        // Yahook Mail (ro), Thunderbird (ro)
        r"(?m)(?:(?<!\s)\s*)?Către\s?:(.+)$",
        // Yahook Mail (ru, uk)
        r"(?m)(?:(?<!\s)\s*)?Кому\s?:(.+)$",
        // Yahook Mail (sv)
        r"(?m)(?:(?<!\s)\s*)?Till\s?:(.+)$",
        // Yahook Mail (tr)
        r"(?m)(?:(?<!\s)\s*)?Kime\s?:(.+)$",
    ])
});

pub(crate) static ORIGINAL_REPLY_TO: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en)
        r"(?m)^[^\S\n]*Reply-To\s?:(.+)$",
        // Apple Mail (hr)
        r"(?m)^[^\S\n]*Odgovori na\s?:(.+)$",
        // Apple Mail (cs)
        r"(?m)^[^\S\n]*Odpověď na\s?:(.+)$",
        // Apple Mail (da)
        r"(?m)^[^\S\n]*Svar til\s?:(.+)$",
        // Apple Mail (nl)
        r"(?m)^[^\S\n]*Antwoord aan\s?:(.+)$",
        // Apple Mail (fi)
        r"(?m)^[^\S\n]*Vastaus\s?:(.+)$",
        // Apple Mail (fr)
        r"(?m)^[^\S\n]*Répondre à\s?:(.+)$",
        // Apple Mail (de)
        r"(?m)^[^\S\n]*Antwort an\s?:(.+)$",
        // Apple Mail (hu)
        r"(?m)^[^\S\n]*Válaszcím\s?:(.+)$",
        // Apple Mail (it)
        r"(?m)^[^\S\n]*Rispondi a\s?:(.+)$",
        // Apple Mail (no)
        r"(?m)^[^\S\n]*Svar til\s?:(.+)$",
        // Apple Mail (pl)
        r"(?m)^[^\S\n]*Odpowiedź-do\s?:(.+)$",
        // Apple Mail (pt)
        r"(?m)^[^\S\n]*Responder A\s?:(.+)$",
        // Apple Mail (pt-br, es)
        r"(?m)^[^\S\n]*Responder a\s?:(.+)$",
        // Apple Mail (ro)
        r"(?m)^[^\S\n]*Răspuns către\s?:(.+)$",
        // Apple Mail (ru)
        r"(?m)^[^\S\n]*Ответ-Кому\s?:(.+)$",
        // Apple Mail (sk)
        r"(?m)^[^\S\n]*Odpovedať-Pre\s?:(.+)$",
        // Apple Mail (sv)
        r"(?m)^[^\S\n]*Svara till\s?:(.+)$",
        // Apple Mail (tr)
        r"(?m)^[^\S\n]*Yanıt Adresi\s?:(.+)$",
        // Apple Mail (uk)
        r"(?m)^[^\S\n]*Кому відповісти\s?:(.+)$",
    ])
});

pub(crate) static ORIGINAL_CC: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en, da, es, fr, hr, it, pt, pt-br, ro, sk), Gmail (all locales), Outlook Live / 365 (all locales),
        // New Outlook 2019 (da, de, en, fr, it, pt-br), Missive (en), HubSpot (de, en, es, it, nl, pt-br)
        r"(?m)^(?:\*\s*|[^\S\n]*)Cc\s?:\*?(.+)$",
        // New Outlook 2019 (es, nl, pt), Thunderbird (da, en, es, fi, hr, hu, it, nl, no, pt, pt-br, ro, tr, uk)
        r"(?m)^[^\S\n]*CC\s?:(.+)$",
        // Apple Mail (cs, de, nl), New Outlook 2019 (cs), Thunderbird (cs)
        r"(?m)^[^\S\n]*Kopie\s?:(.+)$",
        // Apple Mail (fi), New Outlook 2019 (fi), HubSpot (fi)
        r"(?m)^[^\S\n]*Kopio\s?:(.+)$",
        // Apple Mail (hu)
        r"(?m)^[^\S\n]*Másolat\s?:(.+)$",
        // Apple Mail (no)
        r"(?m)^[^\S\n]*Kopi\s?:(.+)$",
        // Apple Mail (pl)
        r"(?m)^[^\S\n]*Dw\s?:(.+)$",
        // Apple Mail (ru), New Outlook 2019 (ru), Thunderbird (ru)
        r"(?m)^[^\S\n]*Копия\s?:(.+)$",
        // Apple Mail (sv), New Outlook 2019 (sv), Thunderbird (pl, sv), HubSpot (sv)
        r"(?m)^[^\S\n]*Kopia\s?:(.+)$",
        // Apple Mail (tr)
        r"(?m)^[^\S\n]*Bilgi\s?:(.+)$",
        // Apple Mail (uk),
        r"(?m)^[^\S\n]*Копія\s?:(.+)$",
        // New Outlook 2019 (hu)
        r"(?m)^[^\S\n]*Másolatot kap\s?:(.+)$",
        // New Outlook 2019 (sk), Thunderbird (sk)
        r"(?m)^[^\S\n]*Kópia\s?:(.+)$",
        // New Outlook 2019 (pl), HubSpot (pl)
        r"(?m)^[^\S\n]*DW\s?:(.+)$",
        // Thunderbird (de)
        r"(?m)^[^\S\n]*Kopie \(CC\)\s?:(.+)$",
        // Thunderbird (fr)
        r"(?m)^[^\S\n]*Copie à\s?:(.+)$",
        // HubSpot (ja)
        r"(?m)^[^\S\n]*CC：(.+)$",
    ])
});

pub(crate) static ORIGINAL_CC_LAX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Yahoo Mail (da, en, it, nl, pt, pt-br, ro, tr)
        r"(?m)(?:(?<!\s)\s*)?Cc\s?:(.+)$",
        // Yahoo Mail (de, es)
        r"(?m)(?:(?<!\s)\s*)?CC\s?:(.+)$",
        // Yahoo Mail (cs)
        r"(?m)(?:(?<!\s)\s*)?Kopie\s?:(.+)$",
        // Yahoo Mail (fi)
        r"(?m)(?:(?<!\s)\s*)?Kopio\s?:(.+)$",
        // Yahoo Mail (hu)
        r"(?m)(?:(?<!\s)\s*)?Másolat\s?:(.+)$",
        // Yahoo Mail (no)
        r"(?m)(?:(?<!\s)\s*)?Kopi\s?:(.+)$",
        // Yahoo Mail (pl)
        r"(?m)(?:(?<!\s)\s*)?Dw\s?:(.+)$",
        // Yahoo Mail (ru)
        r"(?m)(?:(?<!\s)\s*)?Копия\s?:(.+)$",
        // Yahoo Mail (sk)
        r"(?m)(?:(?<!\s)\s*)?Kópia\s?:(.+)$",
        // Yahoo Mail (sv)
        r"(?m)(?:(?<!\s)\s*)?Kopia\s?:(.+)$",
        // Yahoo Mail (uk)
        r"(?m)(?:(?<!\s)\s*)?Копія\s?:(.+)$",
    ])
});

pub(crate) static ORIGINAL_DATE: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Apple Mail (en, fr), Gmail (all locales), New Outlook 2019 (en, fr), Thunderbird (da, en, fr), Missive (en), HubSpot (en, fr)
        r"(?m)^[^\S\n]*Date\s?:(.+)$",
        // Apple Mail (cs, de, hr, nl, sv), New Outlook 2019 (cs, de, nl, sv), Thunderbird (cs, de, hr, nl, sv), HubSpot (de, nl, sv)
        r"(?m)^[^\S\n]*Datum\s?:(.+)$",
        // Apple Mail (da, no), New Outlook 2019 (da), Thunderbird (no)
        r"(?m)^[^\S\n]*Dato\s?:(.+)$",
        // New Outlook 2019 (fr)
        r"(?m)^[^\S\n]*Envoyé\s?:(.+)$",
        // Apple Mail (es), New Outlook 2019 (es), Thunderbird (es), HubSpot (es)
        r"(?m)^[^\S\n]*Fecha\s?:(.+)$",
        // Apple Mail (fi), New Outlook 2019 (fi), HubSpot (fi)
        r"(?m)^[^\S\n]*Päivämäärä\s?:(.+)$",
        // Apple Mail (hu, sk), New Outlook 2019 (sk), Thunderbird (hu, sk)
        r"(?m)^[^\S\n]*Dátum\s?:(.+)$",
        // Apple Mail (it, pl, pt, pt-br), New Outlook 2019 (it, pl, pt, pt-br), Thunderbird (it, pl, pt, pt-br), HubSpot (it, pl, pt-br)
        r"(?m)^[^\S\n]*Data\s?:(.+)$",
        // Apple Mail (ro), Thunderbird (ro)
        r"(?m)^[^\S\n]*Dată\s?:(.+)$",
        r"(?m)^[^\S\n]*Дата\s?:(.+)$",
        // Apple Mail (ru, uk), New Outlook 2019 (ru), Thunderbird (ru, uk)
        r"(?m)^[^\S\n]*Tarih\s?:(.+)$", // Apple Mail (tr), Thunderbird (tr)
        // Outlook Live / 365 (all locales)
        r"(?m)^(?:\*\s*|[^\S\n]*)Sent\s?:\*?(.+)$",
        // Thunderbird (fi)
        r"(?m)^[^\S\n]*Päiväys\s?:(.+)$",
        // HubSpot (ja)
        r"(?m)^[^\S\n]*日付：(.+)$",
    ])
});

pub(crate) static ORIGINAL_DATE_LAX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // Yahoo Mail (cs)
        r"(?m)(?:(?<!\s)\s*)?Datum\s?:(.+)$",
        // Yahoo Mail (da, no)
        r"(?m)(?:(?<!\s)\s*)?Sendt\s?:(.+)$",
        // Yahoo Mail (de)
        r"(?m)(?:(?<!\s)\s*)?Gesendet\s?:(.+)$",
        // Yahoo Mail (en)
        r"(?m)(?:(?<!\s)\s*)?Sent\s?:(.+)$",
        // Yahoo Mail (es, pt, pt-br)
        r"(?m)(?:(?<!\s)\s*)?Enviado\s?:(.+)$",
        // Yahoo Mail (fr)
        r"(?m)(?:(?<!\s)\s*)?Envoyé\s?:(.+)$",
        // Yahoo Mail (fi)
        r"(?m)(?:(?<!\s)\s*)?Lähetetty\s?:(.+)$",
        // Yahoo Mail (hu)
        r"(?m)(?:(?<!\s)\s*)?Elküldve\s?:(.+)$",
        // Yahoo Mail (it)
        r"(?m)(?:(?<!\s)\s*)?Inviato\s?:(.+)$",
        // Yahoo Mail (it)
        r"(?m)(?:(?<!\s)\s*)?Verzonden\s?:(.+)$",
        // Yahoo Mail (pl)
        r"(?m)(?:(?<!\s)\s*)?Wysłano\s?:(.+)$",
        // Yahoo Mail (ro)
        r"(?m)(?:(?<!\s)\s*)?Trimis\s?:(.+)$",
        // Yahoo Mail (ru)
        r"(?m)(?:(?<!\s)\s*)?Отправлено\s?:(.+)$",
        // Yahoo Mail (sk)
        r"(?m)(?:(?<!\s)\s*)?Odoslané\s?:(.+)$",
        // Yahoo Mail (sv)
        r"(?m)(?:(?<!\s)\s*)?Skickat\s?:(.+)$",
        // Yahoo Mail (tr)
        r"(?m)(?:(?<!\s)\s*)?Gönderilen\s?:(.+)$",
        // Yahoo Mail (uk)
        r"(?m)(?:(?<!\s)\s*)?Відправлено\s?:(.+)$",
    ])
});

pub(crate) static MAILBOX: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    patterns(&[
        // "<walter.sheltan@acme.com<mailto:walter.sheltan@acme.com>>"
        r"^\s?\n?\s*<[^<>]+?<mailto\:(.+?)>>",
        // "Walter Sheltan <walter.sheltan@acme.com<mailto:walter.sheltan@acme.com>>"
        r"^([^\S\n]|.+?(?<!\s))\s*<[^<>]+?<mailto\:(.+?)>>",
        // "Walter Sheltan <mailto:walter.sheltan@acme.com>" or "Walter Sheltan [mailto:walter.sheltan@acme.com]" or "walter.sheltan@acme.com <mailto:walter.sheltan@acme.com>"
        r"^([^\S\n]|.+?(?<!\s))\s*[\[|<]mailto\:(.+?)[\]|>]",
        // "'Walter Sheltan' <walter.sheltan@acme.com>" or "'Walter Sheltan' [walter.sheltan@acme.com]" or "'walter.sheltan@acme.com' <walter.sheltan@acme.com>"
        r"^\'(.+?)\'\s?\n?\s*[\[|<](.+?)[\]|>]",
        // ""'Walter Sheltan'" <walter.sheltan@acme.com>" or ""'Walter Sheltan'" [walter.sheltan@acme.com]" or ""'walter.sheltan@acme.com'" <walter.sheltan@acme.com>"
        r#"^\"\'(.+?)\'\"\s?\n?\s*[\[|<](.+?)[\]|>]"#,
        // ""Walter Sheltan" <walter.sheltan@acme.com>" or ""Walter Sheltan" [walter.sheltan@acme.com]" or ""walter.sheltan@acme.com" <walter.sheltan@acme.com>"
        r#"^\"(.+?)\"\s?\n?\s*[\[|<](.+?)[\]|>]"#,
        // "Walter Sheltan <walter.sheltan@acme.com>" or "Walter Sheltan [walter.sheltan@acme.com]" or "walter.sheltan@acme.com <walter.sheltan@acme.com>"
        r"^(\s|[^,;]+?(?<!\s))\s*[\[|<](.+?)[\]|>]",
        // "<walter.sheltan@acme.com>"
        r"^(.?)\s?\n?\s*[\[|<](.+?)[\]|>]",
        // "walter.sheltan@acme.com"
        r"^([^\s@,;]+@[^\s@,;]+\.[^\s@,;]+)",
        // "Walter, Sheltan <walter.sheltan@acme.com>" or "Walter, Sheltan [walter.sheltan@acme.com]"
        r"^([^;](?:[^\S\n]|.+?(?<!\s)))\s*[\[|<](.+?)[\]|>]",
    ])
});

// The first three MAILBOX patterns need "mailto:". A recipients line only loses text as its
// mailboxes are read, so one without "mailto:" never gains it: parse_mailbox leaves them out.
pub(crate) fn mailbox_without_mailto() -> &'static [Pattern] {
    &MAILBOX[3..]
}

pub(crate) static MAILBOX_ADDRESS: LazyLock<Vec<Pattern>> =
    LazyLock::new(|| patterns(&[r"^(([^\s@,;<>]+)@([^\s@,;<>]{2,}))$"]));
