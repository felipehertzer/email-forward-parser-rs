//! Running a list of patterns over a text, as the Python package's `loop.py` does.

use regex::Captures;

use crate::regexs::Pattern;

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

/// The match that starts earliest, the first listed on a tie.
pub(crate) fn first_match<'h, 'p>(
    regexes: impl IntoIterator<Item = &'p Pattern>,
    string: &'h str,
) -> Option<Captures<'h>> {
    let mut best: Option<(usize, Captures<'h>)> = None;
    for regex in regexes {
        let Some(captures) = regex.regex.captures(string) else {
            continue;
        };
        let start = captures.get_match().start();
        if best.as_ref().is_none_or(|(kept, _)| start < *kept) {
            best = Some((start, captures));
            if start == 0 {
                // No later pattern can match earlier, and ties keep the first one.
                break;
            }
        }
    }
    best.map(|(_, captures)| captures)
}

/// The groups of the [`first_match`] (group 0 first, "" for a group that took no part).
pub(crate) fn loop_regexes_match<'h>(regexes: &[Pattern], string: &'h str) -> Option<Vec<&'h str>> {
    let groups = first_match(regexes, string)?
        .iter()
        .map(|group| group.map_or("", |group| group.as_str()))
        .collect();
    Some(groups)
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
            loop_regexes_match(&regexes, text).expect("match").join("|")
        };
        let (later, earlier, tie) = ("c", "b", "bc");

        assert_eq!(first_found(&[earlier, later], "abc"), "b");
        assert_eq!(first_found(&[later, earlier], "abc"), "b");
        assert_eq!(first_found(&[earlier, tie], "bc"), "b");
        assert_eq!(first_found(&["(x)?b"], "bc"), "b|");
        assert!(loop_regexes_match(&patterns(&["z"]), "abc").is_none());
    }

    #[test]
    fn a_text_no_pattern_matches_is_kept() {
        assert_eq!(
            loop_regexes_replace(&patterns(&["missing"]), "keep"),
            "keep"
        );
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
