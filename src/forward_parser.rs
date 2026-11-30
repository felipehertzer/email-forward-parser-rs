//! Find the forwarded message in an email body and read its headers.

use crate::loops::{loop_regexes_match, loop_regexes_replace, loop_regexes_split};
use crate::regexs::{self, MAILBOX_SEPARATORS, Pattern, py_strip};
use crate::utils;

/// The name and address of a mailbox.
///
/// When a mailbox has no valid address, `address` is empty and the text is in `name`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MailboxResult {
    pub name: String,
    pub address: String,
}

impl MailboxResult {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            address: address.into(),
        }
    }
}

/// A body split around the forwarded message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseBodyResult {
    /// The whole body, with its line breaks and spaces normalized.
    pub body: String,
    /// What the forwarder wrote before the forwarded message.
    pub message: String,
    /// The forwarded message: its headers and body.
    pub email: String,
}

/// What the forwarded message says about itself. Missing fields are empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OriginalMetadata {
    pub date: String,
    pub subject: String,
    pub body: String,
    pub from: MailboxResult,
    pub to: Vec<MailboxResult>,
    pub cc: Vec<MailboxResult>,
}

/// The result of [`get_forwarded_metadata`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForwardMetadata {
    /// Whether a forwarded message was found.
    pub forwarded: bool,
    /// What the forwarder wrote before the forwarded message.
    pub message: String,
    /// The forwarded message.
    pub email: OriginalMetadata,
}

/// What follows a forwarding prefix ("Fwd:", "TR:", ...) in a subject, or "".
pub fn parse_subject(subject: &str) -> String {
    loop_regexes_match(&regexs::SUBJECT, subject)
        .map(|(groups, _)| py_strip(groups[1]).to_owned())
        .unwrap_or_default()
}

/// Split a body around the forwarded message it holds.
///
/// A separator line ("Begin forwarded message:", "---------- Forwarded message ---------", ...)
/// marks the forwarded message. When the subject said the email is forwarded, a "From:" line
/// can mark it too. Without either, the result is empty.
pub fn parse_body(body: &str, forwarded: bool) -> ParseBodyResult {
    let body = regexs::CARRIAGE_RETURN.replace_all(body, "\n");
    let body = regexs::BYTE_ORDER_MARK.replace_all(&body, "");
    let body = regexs::TRAILING_NON_BREAKING_SPACE.replace_all(&body, "");
    let body = regexs::NON_BREAKING_SPACE
        .replace_all(&body, " ")
        .into_owned();
    // [0]: the message before the separator, [1]: the separator, [2..]: what follows.
    let pieces = loop_regexes_split(regexs::SEPARATOR.iter(), &body, true);
    if pieces.len() > 2 {
        let message = py_strip(pieces[0]).to_owned();
        let email = py_strip(pieces[pieces.len() - 1]).to_owned();
        return ParseBodyResult {
            body,
            message,
            email,
        };
    }

    if forwarded {
        let pieces = loop_regexes_split(regexs::ORIGINAL_FROM.iter(), &body, true);
        if pieces.len() > 2 {
            // [1] is the whole From line and [3] the text after it. The split leaves out an
            // empty last piece, so a body that ends on the From line has no [3].
            let email = format!(
                "{}{}",
                pieces[1],
                pieces.get(3).copied().unwrap_or_default()
            );
            let message = py_strip(pieces[0]).to_owned();
            let email = py_strip(&email).to_owned();
            return ParseBodyResult {
                body,
                message,
                email,
            };
        }
    }
    ParseBodyResult::default()
}

/// The body of the forwarded message: what follows its headers.
pub fn parse_original_body(text: &str) -> String {
    let regexes: [&[Pattern]; 4] = [
        &regexs::ORIGINAL_SUBJECT,
        &regexs::ORIGINAL_CC,
        &regexs::ORIGINAL_TO,
        &regexs::ORIGINAL_REPLY_TO,
    ];
    for regex in regexes {
        let pieces = loop_regexes_split(regex, text, true);
        // [3] is the text after the header line, or, when the header occurs again (more than
        // four pieces), the gap before that next occurrence. Blank lines alone between two
        // occurrences are not a body.
        if pieces.len() > 3
            && pieces[3].starts_with("\n\n")
            && (pieces.len() == 4 || !py_strip(pieces[3]).is_empty())
        {
            return py_strip(pieces[3]).to_owned();
        }
    }
    let subject_patterns = regexs::ORIGINAL_SUBJECT
        .iter()
        .chain(regexs::ORIGINAL_SUBJECT_LAX.iter());
    let pieces = loop_regexes_split(subject_patterns, text, true);
    if pieces.len() > 3 {
        return py_strip(pieces[3]).to_owned();
    }
    py_strip(text).to_owned()
}

/// Read the forwarded message: `text` is the message, `body` the whole body it came from.
pub fn parse_original_email(text: &str, body: &str) -> OriginalMetadata {
    let text = regexs::BYTE_ORDER_MARK.replace_all(text, "");
    let text = regexs::QUOTE_LINE_BREAK_OPTIONAL.replace_all(&text, "");
    let text = regexs::QUOTE_LINE_BREAK.replace_all(&text, "");
    let text = regexs::QUOTE.replace_all(&text, "");
    let text = regexs::FOUR_SPACES.replace_all(&text, "");
    OriginalMetadata {
        body: parse_original_body(&text),
        from: parse_original_from(&text, body),
        to: parse_original_to(&text, body),
        cc: parse_original_cc(&text, body),
        subject: parse_original_subject(&text),
        date: parse_original_date(&text, body),
    }
}

/// The mailboxes of `text`'s header when it has an address, else those of `body`'s when that
/// has one, else `text`'s.
fn mailboxes_preferring_addresses(
    regexes: &[Pattern],
    text: &str,
    body: &str,
) -> Vec<MailboxResult> {
    let text_mailboxes = parse_mailbox(regexes, text);
    let body_mailboxes = parse_mailbox(regexes, body);
    match text_mailboxes.first() {
        None => body_mailboxes,
        Some(first) if first.address.is_empty() => {
            if body_mailboxes
                .first()
                .is_some_and(|mailbox| !mailbox.address.is_empty())
            {
                body_mailboxes
            } else {
                text_mailboxes
            }
        }
        Some(_) => text_mailboxes,
    }
}

/// The sender of the forwarded message.
pub fn parse_original_from(text: &str, body: &str) -> MailboxResult {
    let authors = mailboxes_preferring_addresses(&regexs::ORIGINAL_FROM, text, body);
    if let Some(author) = authors.into_iter().next() {
        if !author.address.is_empty() {
            return author;
        }
        if !author.name.is_empty() {
            // Some clients (e.g. Gmail) wrap a long "From:" line right after the "<", leaving
            // the address on the next line. Rejoin such lines and retry before settling for a
            // name without an address.
            for candidate in [text, body] {
                let joined = regexs::WRAPPED_ADDRESS_BRACKET.replace_all(candidate, "${1}");
                if joined == candidate {
                    continue;
                }
                let retry = parse_mailbox(&regexs::ORIGINAL_FROM, &joined);
                if let Some(first) = retry
                    .into_iter()
                    .next()
                    .filter(|first| !first.address.is_empty())
                {
                    return first;
                }
            }
            let name = author.name.trim_end_matches(['<', '[', ' ']);
            return MailboxResult::new(py_strip(name), "");
        }
    }

    if let Some(separator) = separator_with_information(body) {
        return prepare_mailbox(separator.from_name, separator.from_address);
    }

    if let Some((groups, _)) = loop_regexes_match(&regexs::ORIGINAL_FROM_LAX, text)
        && groups.len() > 1
    {
        return prepare_mailbox(groups[2], groups[3]);
    }
    MailboxResult::default()
}

/// The sender and date an Outlook 2019 separator line gives ('On …, "Name" <address> wrote:').
#[derive(Default)]
struct SeparatorInformation<'h> {
    from_name: &'h str,
    from_address: &'h str,
    date: &'h str,
}

/// What the earliest separator line of `body` gives, when there is one. A separator line past
/// the start of `body` gives nothing: the Python package reads its groups with `match()`.
fn separator_with_information(body: &str) -> Option<SeparatorInformation<'_>> {
    let (groups, pattern) = loop_regexes_match(&regexs::SEPARATOR_WITH_INFORMATION, body)?;
    if groups.len() != 4 {
        return None;
    }
    let Some(captures) = utils::find_named_matches(pattern, body) else {
        return Some(SeparatorInformation::default());
    };
    let group = |name| captures.name(name).map_or("", |group| group.as_str());
    Some(SeparatorInformation {
        from_name: group("from_name"),
        from_address: group("from_address"),
        date: group("date"),
    })
}

/// The recipients of the forwarded message.
pub fn parse_original_to(text: &str, body: &str) -> Vec<MailboxResult> {
    let recipients = mailboxes_preferring_addresses(&regexs::ORIGINAL_TO, text, body);
    if !recipients.is_empty() {
        return recipients;
    }
    let text = loop_regexes_replace(&regexs::ORIGINAL_SUBJECT_LAX, text);
    let text = loop_regexes_replace(&regexs::ORIGINAL_DATE_LAX, &text);
    let text = loop_regexes_replace(&regexs::ORIGINAL_CC_LAX, &text);
    parse_mailbox(&regexs::ORIGINAL_TO_LAX, &text)
}

/// The carbon-copy recipients of the forwarded message.
pub fn parse_original_cc(text: &str, body: &str) -> Vec<MailboxResult> {
    let recipients = parse_mailbox(&regexs::ORIGINAL_CC, text);
    let recipients = if recipients.is_empty() {
        parse_mailbox(&regexs::ORIGINAL_CC, body)
    } else {
        recipients
    };
    if !recipients.is_empty() {
        return recipients;
    }
    let text = loop_regexes_replace(&regexs::ORIGINAL_SUBJECT_LAX, text);
    let text = loop_regexes_replace(&regexs::ORIGINAL_DATE_LAX, &text);
    parse_mailbox(&regexs::ORIGINAL_CC_LAX, &text)
}

/// The subject of the forwarded message.
pub fn parse_original_subject(text: &str) -> String {
    loop_regexes_match(&regexs::ORIGINAL_SUBJECT, text)
        .or_else(|| loop_regexes_match(&regexs::ORIGINAL_SUBJECT_LAX, text))
        .map(|(groups, _)| py_strip(groups[1]).to_owned())
        .unwrap_or_default()
}

/// The date of the forwarded message, as written.
pub fn parse_original_date(text: &str, body: &str) -> String {
    let found = loop_regexes_match(&regexs::ORIGINAL_DATE, text)
        .or_else(|| loop_regexes_match(&regexs::ORIGINAL_DATE, body));
    if let Some((groups, _)) = found {
        return py_strip(groups[1]).to_owned();
    }
    if let Some(separator) = separator_with_information(body) {
        return py_strip(separator.date).to_owned();
    }
    let text = loop_regexes_replace(&regexs::ORIGINAL_SUBJECT_LAX, text);
    loop_regexes_match(&regexs::ORIGINAL_DATE_LAX, &text)
        .map(|(groups, _)| py_strip(groups[1]).to_owned())
        .unwrap_or_default()
}

/// The mailboxes of the first header line `regexes` find in `text`.
pub(crate) fn parse_mailbox(regexes: &[Pattern], text: &str) -> Vec<MailboxResult> {
    let Some((groups, _)) = loop_regexes_match(regexes, text) else {
        return Vec::new();
    };
    let mut line = py_strip(groups[groups.len() - 1]).to_owned();
    if line.is_empty() {
        return Vec::new();
    }
    let mailbox_regexes: &[Pattern] = if line.contains("mailto:") {
        &regexs::MAILBOX
    } else {
        regexs::mailbox_without_mailto()
    };
    let mut mailboxes = Vec::new();
    while !line.is_empty() {
        let Some((found, _)) = loop_regexes_match(mailbox_regexes, &line) else {
            mailboxes.push(prepare_mailbox("", &line));
            break;
        };
        let (name, address) = if found.len() == 3 {
            (found[1], found[2])
        } else {
            ("", found[1])
        };
        mailboxes.push(prepare_mailbox(name, address));
        let rest = line.replacen(found[0], "", 1);
        let mut rest = py_strip(&rest);
        if rest.starts_with(MAILBOX_SEPARATORS) {
            rest = py_strip(&rest[1..]);
        }
        line = rest.to_owned();
    }
    mailboxes
}

/// A mailbox from a name and an address, moving the address to the name when it is not one.
pub fn prepare_mailbox(name: &str, address: &str) -> MailboxResult {
    let mut name = py_strip(name);
    let mut address = py_strip(address);
    if loop_regexes_match(&regexs::MAILBOX_ADDRESS, address).is_none() {
        name = address;
        address = "";
    }
    if address == name {
        name = "";
    }
    MailboxResult::new(py_strip(name), py_strip(address))
}

/// Whether `body` (with its `subject`) is a forwarded email, and what the forwarded message is.
///
/// `subject` is optional. Passing it lets a forward with a "Fwd:" subject but no separator line
/// be found by its "From:" line.
pub fn get_forwarded_metadata(body: &str, subject: Option<&str>) -> ForwardMetadata {
    let mut email = OriginalMetadata::default();
    let mut forwarded = false;
    let mut body_result = ParseBodyResult::default();
    let mut parsed_subject = String::new();

    // An empty subject counts as none, including one that preprocessing leaves empty.
    let subject = subject
        .filter(|subject| !subject.is_empty())
        .map(utils::preprocess_string);
    if let Some(subject) = &subject {
        parsed_subject = parse_subject(subject);
        forwarded = !parsed_subject.is_empty();
    }

    if subject.as_deref().is_none_or(str::is_empty) || forwarded {
        let body = utils::preprocess_string(body);
        body_result = parse_body(&body, forwarded);
        if !body_result.email.is_empty() {
            forwarded = true;
            email = parse_original_email(&body_result.email, &body_result.body);
        }
    }
    if !parsed_subject.is_empty() {
        email.subject = parsed_subject;
    }
    ForwardMetadata {
        forwarded,
        message: body_result.message,
        email,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const GMAIL_SEPARATOR: &str = "---------- Forwarded message ---------";

    const GMAIL_FORWARD: &str = "Hi team

---------- Forwarded message ---------
From: Jane Doe <jane@example.com>
Date: Mon, 1 Jan 2024 at 12:00 PM
Subject: Original subject
To: Alice <alice@example.com>; Bob <bob@example.com>
Cc: Charlie <charlie@example.com>; Dana <dana@example.com>

Original body.
";

    fn mailbox(name: &str, address: &str) -> MailboxResult {
        MailboxResult::new(name, address)
    }

    fn elapsed(parse: impl FnOnce()) -> Duration {
        let start = Instant::now();
        parse();
        start.elapsed()
    }

    #[test]
    fn parse_gmail_forwarded_body_with_semicolon_recipients() {
        let result = get_forwarded_metadata(GMAIL_FORWARD, Some("Fwd: Original subject"));

        assert!(result.forwarded);
        assert_eq!(result.message, "Hi team");
        assert_eq!(result.email.subject, "Original subject");
        assert_eq!(result.email.date, "Mon, 1 Jan 2024 at 12:00 PM");
        assert_eq!(result.email.body, "Original body.");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(
            result.email.to,
            [
                mailbox("Alice", "alice@example.com"),
                mailbox("Bob", "bob@example.com")
            ]
        );
        assert_eq!(
            result.email.cc,
            [
                mailbox("Charlie", "charlie@example.com"),
                mailbox("Dana", "dana@example.com")
            ]
        );
    }

    #[test]
    fn parse_gmail_forwarded_body_with_wrapped_from_line() {
        // Gmail wraps a long "From:" line after the "<", putting the address on its own line.
        let body = "FYI

---------- Forwarded message ---------
From: Some Very Long Display Name <
some.very.long.address@privaterelay.example.com>
Date: Sun, 13 Sept 2026 at 11:34
Subject: Original subject
To: <me@example.com>

Original body.
";
        let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));

        assert!(result.forwarded);
        assert_eq!(
            result.email.from,
            mailbox(
                "Some Very Long Display Name",
                "some.very.long.address@privaterelay.example.com"
            )
        );
        assert_eq!(result.email.subject, "Original subject");
        assert_eq!(result.email.body, "Original body.");
    }

    #[test]
    fn parse_apple_forwarded_body_without_subject() {
        let body = "Personal note

Begin forwarded message:

From: Jane Doe <jane@example.com>
Date: Mon, 1 Jan 2024 at 12:00 PM
Subject: Original subject
To: Bob <bob@example.com>

Original body.
";
        let result = get_forwarded_metadata(body, None);

        assert!(result.forwarded);
        assert_eq!(result.message, "Personal note");
        assert_eq!(result.email.subject, "Original subject");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(result.email.to, [mailbox("Bob", "bob@example.com")]);
        assert_eq!(result.email.body, "Original body.");
    }

    #[test]
    fn encoded_forwarded_subject_is_decoded() {
        let result =
            get_forwarded_metadata(GMAIL_FORWARD, Some("=?UTF-8?Q?Fwd:_Original_subject?="));

        assert!(result.forwarded);
        assert_eq!(result.email.subject, "Original subject");
    }

    #[test]
    fn parse_mailbox_strips_semicolon_separators_from_bare_addresses() {
        let result = parse_mailbox(
            &regexs::ORIGINAL_TO,
            "To: alice@example.com; bob@example.com",
        );

        assert_eq!(
            result,
            [
                mailbox("", "alice@example.com"),
                mailbox("", "bob@example.com")
            ]
        );
    }

    #[test]
    fn parse_forwarded_body_keeps_name_only_from_line() {
        let body = "FYI

________________________________
From: Smith, John
Sent: Sunday, 13 September 2026 11:34
To: Me
Subject: Original subject

Original body.
";
        let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));

        assert!(result.forwarded);
        assert_eq!(result.email.from, mailbox("Smith, John", ""));
    }

    #[test]
    fn parse_forwarded_body_with_wrapped_from_line_without_address() {
        let body = "FYI

---------- Forwarded message ---------
From: Some Very Long Display Name <
not an address>
Date: Sun, 13 Sept 2026 at 11:34
Subject: Original subject
To: <me@example.com>

Original body.
";
        let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));

        assert!(result.forwarded);
        assert_eq!(
            result.email.from,
            mailbox("Some Very Long Display Name", "")
        );
    }

    #[test]
    fn forwarded_body_ending_on_from_line_does_not_crash() {
        let result = get_forwarded_metadata("note\nFrom: Jane <jane@example.com>", Some("Fwd: x"));

        assert!(result.forwarded);
        assert_eq!(result.message, "note");
        assert_eq!(result.email.from, mailbox("Jane", "jane@example.com"));
    }

    #[test]
    fn encoded_words_in_body_keep_line_structure() {
        let body = format!(
            "Hi\n\n{GMAIL_SEPARATOR}\nFrom: =?utf-8?q?J=C3=B6rg?= <jorg@example.com>\n\
             Subject: Hello\nTo: bob@example.com\n\nLine one.\nLine two."
        );
        let result = get_forwarded_metadata(&body, None);

        assert!(result.forwarded);
        assert_eq!(result.message, "Hi");
        assert_eq!(result.email.from, mailbox("Jörg", "jorg@example.com"));
        assert_eq!(result.email.body, "Line one.\nLine two.");
    }

    #[test]
    fn byte_order_mark_pattern_does_not_eat_thorn_ff() {
        let body = format!(
            "{GMAIL_SEPARATOR}\nFrom: Jane <jane@example.com>\nSubject: s\n\nSize: 3\u{FE}FF."
        );

        assert_eq!(
            get_forwarded_metadata(&body, None).email.body,
            "Size: 3\u{FE}FF."
        );
        assert_eq!(regexs::BYTE_ORDER_MARK.replace_all("a\u{FEFF}b", ""), "ab");
    }

    #[test]
    fn romanian_and_ukrainian_from_labels_match_without_space() {
        let romanian = format!("{GMAIL_SEPARATOR}\nDe la: jane@example.com\nSubiectul: s\n\nbody");
        // Apple Mail (uk) "Від кого:" and "Тема:", with the Cyrillic letters that look Latin
        // spelled by code point.
        let ukrainian = "Початок листа, що пересилається:\n\n\
                         \u{412}\u{456}д кого: jane@example.com\n\u{422}\u{435}м\u{430}: s\n\nbody";

        for body in [romanian.as_str(), ukrainian] {
            assert_eq!(
                get_forwarded_metadata(body, None).email.from,
                mailbox("", "jane@example.com")
            );
        }
    }

    #[test]
    fn lax_polish_cc_label_requires_colon() {
        let body = "----- Forwarded Message ----- From: Jane <jane@example.com> \
                    To: Bob <bob@example.com> Sent: Mon Subject: Hi\n\nDwight says hi";

        assert!(
            get_forwarded_metadata(body, Some("Fwd: Hi"))
                .email
                .cc
                .is_empty()
        );
    }

    #[test]
    fn quote_marker_and_blank_lines_before_separator_stay_out_of_message() {
        let body = "note\n>\n\nBegin forwarded message:\n\n\
                    From: Jane <jane@example.com>\nSubject: s\nTo: bob@example.com\n\nbody";

        assert_eq!(get_forwarded_metadata(body, None).message, "note");
    }

    #[test]
    fn blank_lines_between_repeated_headers_are_not_the_body() {
        let text = "From: a@example.com\nCc: a@example.com\n\n\nCc: b@example.com\nTo: c@example.com\n\nBody";

        assert_eq!(parse_original_body(text), "Body");
    }

    #[test]
    fn mailbox_address_keeps_optional_dot_semantics() {
        assert_eq!(
            prepare_mailbox("", "user@localhost"),
            mailbox("", "user@localhost")
        );
        assert_eq!(prepare_mailbox("", "a@b"), mailbox("a@b", ""));
    }

    #[test]
    fn blank_line_runs_parse_in_linear_time() {
        let header = format!(
            "{GMAIL_SEPARATOR}\nFrom: Jane <jane@example.com>\nSubject: s\nTo: b@example.com\n\n"
        );
        let limit = Duration::from_secs(1);

        let body = format!("Hi\n{}x", "\n".repeat(20_000));
        assert!(elapsed(|| drop(get_forwarded_metadata(&body, None))) < limit);
        let body = format!("{header}a\n{}x", "\n".repeat(20_000));
        assert!(elapsed(|| drop(get_forwarded_metadata(&body, None))) < limit);
    }

    #[test]
    fn long_recipient_lines_parse_quickly() {
        let limit = Duration::from_secs(1);
        let lines = [
            "A <a@example.com>, ".repeat(600),
            "<mailto:".repeat(800),
            format!("x{}y", " ".repeat(20_000)),
        ];
        for line in lines {
            let body = format!("{GMAIL_SEPARATOR}\nFrom: a@example.com\nTo: {line}\n\nbody");
            assert!(elapsed(|| drop(get_forwarded_metadata(&body, None))) < limit);
        }

        let long_token = format!("a@{} x", "b".repeat(30_000));
        assert!(elapsed(|| drop(prepare_mailbox("", &long_token))) < limit);
    }

    #[test]
    fn parse_body_forwarded_subject_without_separator_uses_from_fallback() {
        let body = "Intro
From: Jane Doe <jane@example.com>
Date: Mon, 1 Jan 2024 at 12:00 PM
Subject: Original subject

Original body.
";
        let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));

        assert!(result.forwarded);
        assert_eq!(result.message, "Intro");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(result.email.body, "Original body.");
        assert_eq!(parse_body("plain body", true), ParseBodyResult::default());
    }

    #[test]
    fn original_body_and_header_fallbacks() {
        assert_eq!(parse_original_body("Subject: Hello\nbody"), "body");
        assert_eq!(parse_original_body("No headers\nbody"), "No headers\nbody");
        assert_eq!(
            parse_original_body("Reply-To: reply@example.com\n\nreply body"),
            "reply body"
        );
        assert_eq!(
            parse_original_subject("prefix Subject: Lax subject"),
            "Lax subject"
        );
        assert_eq!(parse_original_subject("No subject"), "");
        assert_eq!(parse_original_date("No date", "Date: Today"), "Today");
        assert_eq!(
            parse_original_date("Subject: s\nSent: Yesterday", ""),
            "Yesterday"
        );
        assert_eq!(
            parse_original_date("prefix Sent: Yesterday", ""),
            "Yesterday"
        );
        assert_eq!(parse_original_date("Subject: s", ""), "");
    }

    #[test]
    fn original_sender_recipient_and_cc_fallbacks() {
        let separator = r#"On Mon, 1 Jan 2024, "Jane Doe" <jane@example.com> wrote:"#;

        assert_eq!(
            parse_original_from("Subject: x", "From: Jane Doe <jane@example.com>"),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(
            parse_original_from("From: Jane Doe", "From: Jane Doe <jane@example.com>"),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(
            parse_original_from("No from here", separator),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(parse_original_date("No date", separator), "Mon, 1 Jan 2024");
        // A separator line that is not at the start of the body gives no name or date.
        let later = format!("intro\n{separator}");
        assert_eq!(
            parse_original_from("No from here", &later),
            MailboxResult::default()
        );
        assert_eq!(parse_original_date("No date", &later), "");
        assert_eq!(
            parse_original_from("prefix From: Jane Doe <jane@example.com>", ""),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(
            parse_original_from("No from", "No from"),
            MailboxResult::default()
        );
        assert_eq!(
            parse_original_to("Subject: x", "To: Bob <bob@example.com>"),
            [mailbox("Bob", "bob@example.com")]
        );
        assert_eq!(
            parse_original_to("To: Bob", "To: Bob <bob@example.com>"),
            [mailbox("Bob", "bob@example.com")]
        );
        assert_eq!(
            parse_original_to(
                "Subject: s\nSent: d\nCc: c@example.com\nTo: Bob <bob@example.com>",
                ""
            ),
            [mailbox("Bob", "bob@example.com")]
        );
        assert_eq!(
            parse_original_cc("Subject: s\nSent: d\nCc: c@example.com", ""),
            [mailbox("", "c@example.com")]
        );
    }

    #[test]
    fn mailbox_and_subject_edges() {
        assert_eq!(parse_subject("Plain subject"), "");
        assert!(parse_mailbox(&regexs::ORIGINAL_TO, "No recipient").is_empty());
        assert!(parse_mailbox(&regexs::ORIGINAL_TO, "To:   ").is_empty());
        assert_eq!(
            parse_mailbox(&regexs::ORIGINAL_TO, "To: not a valid recipient"),
            [mailbox("not a valid recipient", "")]
        );
        assert_eq!(
            prepare_mailbox("", "not address"),
            mailbox("not address", "")
        );
        assert_eq!(
            prepare_mailbox("same@example.com", "same@example.com"),
            mailbox("", "same@example.com")
        );
        assert_eq!(parse_body("plain body", false), ParseBodyResult::default());
        assert!(!get_forwarded_metadata("plain body", Some("Plain subject")).forwarded);
    }

    #[test]
    fn a_subject_preprocessing_empties_counts_as_none() {
        let result = get_forwarded_metadata(GMAIL_FORWARD, Some("\u{0}"));

        assert!(result.forwarded);
        assert_eq!(result.email.subject, "Original subject");
    }
}
