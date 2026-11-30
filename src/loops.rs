//! Running a list of patterns over a text, as the Python package's `loop.py` does.

use crate::regexs::Pattern;
use crate::utils::split_with_regexp;

/// The text with every match of the first pattern that matches removed, or the text as it was.
pub(crate) fn loop_regexes_replace(regexes: &[Pattern], string: &str) -> String {
    for regex in regexes {
        let replaced = regex.remove_all(string);
        // No pattern matches empty text, so a match always shortens it.
        if replaced.len() < string.len() {
            return replaced;
        }
    }
    string.to_owned()
}

/// The split of the text by a pattern that matches it ([`split_with_regexp`]).
///
/// With `highest_position`, the pattern whose first match comes earliest, the first listed on a
/// tie; otherwise the first pattern that matches. Empty when none does.
pub(crate) fn loop_regexes_split<'h, 'p>(
    regexes: impl IntoIterator<Item = &'p Pattern>,
    string: &'h str,
    highest_position: bool,
) -> Vec<&'h str> {
    let mut best: Vec<&'h str> = Vec::new();
    for regex in regexes {
        let current = split_with_regexp(regex, string);
        if current.len() > 1 {
            if !highest_position {
                return current;
            }
            // The first piece is the text before the first match.
            if best.is_empty() || best[0].len() > current[0].len() {
                best = current;
            }
        }
    }
    best
}

/// The match that starts earliest, the first listed on a tie, as its groups (group 0 first, ""
/// for a group that took no part), with the pattern that found it.
pub(crate) fn loop_regexes_match<'h, 'p>(
    regexes: &'p [Pattern],
    string: &'h str,
) -> Option<(Vec<&'h str>, &'p Pattern)> {
    let mut best: Option<(regex::Captures<'h>, &'p Pattern)> = None;
    for regex in regexes {
        let Some(captures) = regex.regex.captures(string) else {
            continue;
        };
        let start = captures
            .get(0)
            .expect("group 0 always participates")
            .start();
        if best
            .as_ref()
            .is_none_or(|(kept, _)| start < kept.get(0).expect("group 0").start())
        {
            best = Some((captures, regex));
            if start == 0 {
                // No later pattern can match earlier, and ties keep the first one.
                break;
            }
        }
    }
    best.map(|(captures, regex)| {
        let groups = captures
            .iter()
            .map(|group| group.map_or("", |group| group.as_str()))
            .collect();
        (groups, regex)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regexs::{ORIGINAL_DATE_LAX, ORIGINAL_FROM_LAX};
    use std::time::{Duration, Instant};

    fn patterns(python: &[&str]) -> Vec<Pattern> {
        python
            .iter()
            .map(|pattern| Pattern::from_python(pattern))
            .collect()
    }

    #[test]
    fn loop_regexes_match_keeps_earliest_then_first_listed() {
        let first_found = |python: &[&str], text: &str| {
            let regexes = patterns(python);
            let (groups, regex) = loop_regexes_match(&regexes, text).expect("match");
            (groups.join("|"), regex.regex.as_str().to_owned())
        };
        let (later, earlier, tie) = ("c", "b", "bc");

        assert_eq!(
            first_found(&[earlier, later], "abc"),
            ("b".into(), "b".into())
        );
        assert_eq!(
            first_found(&[later, earlier], "abc"),
            ("b".into(), "b".into())
        );
        assert_eq!(first_found(&[earlier, tie], "bc"), ("b".into(), "b".into()));
    }

    #[test]
    fn replace_and_split_edges() {
        assert_eq!(
            loop_regexes_replace(&patterns(&["missing"]), "keep"),
            "keep"
        );
        assert_eq!(
            loop_regexes_split(&patterns(&["a", "b"]), "xxb aa", false),
            ["xxb ", "a", "a"]
        );
        assert!(loop_regexes_split(&patterns(&["z"]), "abc", true).is_empty());
    }

    #[test]
    fn lax_patterns_remove_what_python_removes() {
        assert_eq!(
            loop_regexes_replace(&ORIGINAL_DATE_LAX, "To: a Sent: b"),
            "To: a"
        );
        // The first match ends on a space, so the second cannot take the line break before
        // its label (Python's lookbehind sees that space).
        assert_eq!(
            loop_regexes_replace(&ORIGINAL_DATE_LAX, "x Sent: a \nSent: b"),
            "x\n"
        );
        assert_eq!(
            loop_regexes_replace(&ORIGINAL_DATE_LAX, "x Sent: a\n Sent: b"),
            "x"
        );
    }

    #[test]
    fn lax_patterns_scan_whitespace_runs_once() {
        let text = format!(
            "From: a{}\nSent:{}x",
            " ".repeat(20_000),
            " ".repeat(20_000)
        );
        let limit = Duration::from_secs(1);

        let start = Instant::now();
        loop_regexes_match(&ORIGINAL_FROM_LAX, &text);
        assert!(start.elapsed() < limit);
        let start = Instant::now();
        loop_regexes_replace(&ORIGINAL_DATE_LAX, &text);
        assert!(start.elapsed() < limit);
    }
}
