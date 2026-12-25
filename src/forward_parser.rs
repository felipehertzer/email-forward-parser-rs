//! Find the forwarded message in an email body and read its headers.

use std::ops::Range;

use crate::loops::{first_match, loop_regexes_match, loop_regexes_replace};
use crate::regexs::{self, MAILBOX_SEPARATORS, Pattern, is_py_space, py_strip};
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
    /// What the forwarder wrote before the forwarded message.
    pub message: String,
    /// The line that starts the forwarded message, or "" when its headers do.
    pub separator: String,
    /// The forwarded message: its headers and body, with the messages it quotes.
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

/// What follows a forwarding prefix ("Fwd:", "TR:", ...) in a subject. `None` without a prefix.
pub fn parse_subject(subject: &str) -> Option<String> {
    loop_regexes_match(&regexs::SUBJECT, subject).map(|groups| py_strip(groups[1]).to_owned())
}

/// Split a body around the forwarded message it holds.
///
/// A separator line ("Begin forwarded message:", "---------- Forwarded message ---------", ...)
/// marks the forwarded message. When the subject said the email is forwarded, a "From:" line
/// can mark it too. Without either, the result is empty. Of a forwarded thread, the message is
/// the one the forwarder forwarded: the first one, which quotes the others.
pub fn parse_body(body: &str, forwarded: bool) -> ParseBodyResult {
    let body = regexs::CARRIAGE_RETURN.replace_all(body, "\n");
    let body = regexs::BYTE_ORDER_MARK.replace_all(&body, "");
    let body = regexs::TRAILING_NON_BREAKING_SPACE.replace_all(&body, "");
    let body = regexs::NON_BREAKING_SPACE
        .replace_all(&body, " ")
        .into_owned();
    if let Some(separator) = message_separator(&body)
        && separator.end < body.len()
    {
        return ParseBodyResult {
            message: py_strip(&body[..separator.start]).to_owned(),
            separator: py_strip(&body[separator.clone()]).to_owned(),
            email: py_strip(&body[separator.end..]).to_owned(),
        };
    }

    if forwarded && let Some(from) = first_match(&*regexs::ORIGINAL_FROM, &body) {
        let start = from.get_match().start();
        return ParseBodyResult {
            message: py_strip(&body[..start]).to_owned(),
            separator: String::new(),
            email: py_strip(&body[start..]).to_owned(),
        };
    }
    ParseBodyResult::default()
}

/// Where the first separator line that starts a message is.
fn message_separator(text: &str) -> Option<Range<usize>> {
    regexs::SEPARATOR
        .iter()
        .filter_map(|separator| {
            separator
                .captures_iter(text)
                .map(|captures| captures.get_match().range())
                .find(|line| starts_message(text, line))
        })
        // The first listed on a tie.
        .min_by_key(|line| line.start)
}

/// Whether the separator at `line` starts a message.
///
/// Every one does but Outlook's, a bare line of underscores: signatures and legal notices use
/// that line too, so it only counts above a message's "From:" line.
fn starts_message(text: &str, line: &Range<usize>) -> bool {
    let bare = py_strip(&text[line.clone()])
        .bytes()
        .all(|byte| byte == b'_');
    let next = text[line.end..].trim_start_matches(is_py_space);
    let next = next.split('\n').next().unwrap_or_default();
    !bare || first_match(&*regexs::ORIGINAL_FROM, next).is_some()
}

/// Where the forwarded message ends in `text`, which starts with it: where the first message
/// it quotes starts, with a separator line or a "From:" line of its own.
fn message_end(text: &str, separator: &str) -> usize {
    // A separator that names the sender stands for the message's own "From:" line.
    let own = usize::from(sender_and_date(separator).is_none());
    let from = regexs::ORIGINAL_FROM
        .iter()
        .flat_map(|from| from.captures_iter(text).take(own + 1))
        .map(|captures| captures.get_match().start());
    let mut from: Vec<usize> = from.collect();
    from.sort_unstable();
    from.get(own)
        .copied()
        .into_iter()
        .chain(message_separator(text).map(|line| line.start))
        .min()
        .unwrap_or(text.len())
}

/// The body of a message: what follows its headers.
pub fn parse_original_body(text: &str) -> String {
    let regexes: [&[Pattern]; 4] = [
        &regexs::ORIGINAL_SUBJECT,
        &regexs::ORIGINAL_CC,
        &regexs::ORIGINAL_TO,
        &regexs::ORIGINAL_REPLY_TO,
    ];
    for regexes in regexes {
        let Some(header) = first_match(regexes, text) else {
            continue;
        };
        let after = &text[header.get_match().end()..];
        // Blank lines alone between two of these headers are not a body.
        let repeated = first_match(regexes, after)
            .is_some_and(|next| py_strip(&after[..next.get_match().start()]).is_empty());
        if after.starts_with("\n\n") && !repeated {
            return py_strip(after).to_owned();
        }
    }
    let subject = regexs::ORIGINAL_SUBJECT
        .iter()
        .chain(&*regexs::ORIGINAL_SUBJECT_LAX);
    let start = first_match(subject, text).map_or(0, |subject| subject.get_match().end());
    py_strip(&text[start..]).to_owned()
}

/// Read the forwarded message of a [`ParseBodyResult`]: its `email`, and the `separator` that
/// starts it.
///
/// The headers are the message's own. Its body goes on with the messages it quotes.
pub fn parse_original_email(text: &str, separator: &str) -> OriginalMetadata {
    let text = regexs::BYTE_ORDER_MARK.replace_all(text, "");
    let text = regexs::QUOTE_LINE_BREAK_OPTIONAL.replace_all(&text, "");
    let text = regexs::QUOTE_LINE_BREAK.replace_all(&text, "");
    let text = regexs::QUOTE.replace_all(&text, "");
    let text = regexs::FOUR_SPACES.replace_all(&text, "");
    let (message, quoted) = text.split_at(message_end(&text, separator));
    let body = format!("{}\n\n{}", parse_original_body(message), py_strip(quoted));
    OriginalMetadata {
        body: py_strip(&body).to_owned(),
        from: parse_original_from(message, separator),
        to: parse_original_to(message),
        cc: parse_original_cc(message),
        subject: parse_original_subject(message),
        date: parse_original_date(message, separator),
    }
}

/// The sender of the forwarded message, whom an Outlook 2019 `separator` can name.
pub fn parse_original_from(text: &str, separator: &str) -> MailboxResult {
    if let Some((from, _)) = sender_and_date(separator) {
        return from;
    }
    if let Some(author) = parse_mailbox(&regexs::ORIGINAL_FROM, text)
        .into_iter()
        .next()
    {
        if !author.address.is_empty() {
            return author;
        }
        if !author.name.is_empty() {
            // Some clients (Gmail) wrap a long "From:" line right after the "<", leaving the
            // address on the next line: such lines are joined and read again.
            let joined = regexs::WRAPPED_ADDRESS_BRACKET.replace_all(text, "$1");
            return parse_mailbox(&regexs::ORIGINAL_FROM, &joined)
                .into_iter()
                .next()
                .filter(|author| !author.address.is_empty())
                .unwrap_or_else(|| {
                    let name = author.name.trim_end_matches(['<', '[', ' ']);
                    MailboxResult::new(py_strip(name), "")
                });
        }
    }
    loop_regexes_match(&regexs::ORIGINAL_FROM_LAX, text)
        .map(|groups| prepare_mailbox(groups[2], groups[3]))
        .unwrap_or_default()
}

/// The sender and the date an Outlook 2019 separator gives ('On …, "Name" <address> wrote:').
fn sender_and_date(separator: &str) -> Option<(MailboxResult, String)> {
    let captures = first_match(&*regexs::SEPARATOR_WITH_INFORMATION, separator)?;
    let from = prepare_mailbox(&captures["from_name"], &captures["from_address"]);
    Some((from, py_strip(&captures["date"]).to_owned()))
}

/// The recipients of the forwarded message.
pub fn parse_original_to(text: &str) -> Vec<MailboxResult> {
    let recipients = parse_mailbox(&regexs::ORIGINAL_TO, text);
    if !recipients.is_empty() {
        return recipients;
    }
    let text = loop_regexes_replace(&regexs::ORIGINAL_SUBJECT_LAX, text);
    let text = loop_regexes_replace(&regexs::ORIGINAL_DATE_LAX, &text);
    let text = loop_regexes_replace(&regexs::ORIGINAL_CC_LAX, &text);
    parse_mailbox(&regexs::ORIGINAL_TO_LAX, &text)
}

/// The carbon-copy recipients of the forwarded message.
pub fn parse_original_cc(text: &str) -> Vec<MailboxResult> {
    let recipients = parse_mailbox(&regexs::ORIGINAL_CC, text);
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
        .map(|groups| py_strip(groups[1]).to_owned())
        .unwrap_or_default()
}

/// The date of the forwarded message, as written: by an Outlook 2019 `separator`, or a header.
pub fn parse_original_date(text: &str, separator: &str) -> String {
    if let Some((_, date)) = sender_and_date(separator) {
        return date;
    }
    let date = |groups: Vec<&str>| py_strip(groups[1]).to_owned();
    if let Some(groups) = loop_regexes_match(&regexs::ORIGINAL_DATE, text) {
        return date(groups);
    }
    let text = loop_regexes_replace(&regexs::ORIGINAL_SUBJECT_LAX, text);
    loop_regexes_match(&regexs::ORIGINAL_DATE_LAX, &text)
        .map(date)
        .unwrap_or_default()
}

/// The mailboxes of the first header line `regexes` find in `text`.
pub(crate) fn parse_mailbox(regexes: &[Pattern], text: &str) -> Vec<MailboxResult> {
    let Some(groups) = loop_regexes_match(regexes, text) else {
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
        let Some(found) = loop_regexes_match(mailbox_regexes, &line) else {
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
    let mut result = ForwardMetadata::default();

    // An empty subject counts as none, including one that preprocessing leaves empty.
    let subject = subject
        .map(utils::preprocess_string)
        .filter(|subject| !subject.is_empty());
    let forwarded_subject = subject.as_deref().and_then(parse_subject);
    result.forwarded = forwarded_subject.is_some();

    if subject.is_none() || result.forwarded {
        let body = parse_body(&utils::preprocess_string(body), result.forwarded);
        result.message = body.message;
        if !body.email.is_empty() {
            result.forwarded = true;
            result.email = parse_original_email(&body.email, &body.separator);
        }
    }
    // The subject the message was forwarded with, unless it only holds the prefix.
    if let Some(subject) = forwarded_subject.filter(|subject| !subject.is_empty()) {
        result.email.subject = subject;
    }
    result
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
        assert_eq!(parse_original_body("From: Jane\nSubject: Hello"), "");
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
        assert_eq!(parse_original_date("Date: Today", ""), "Today");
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
            parse_original_from("From: Bob <bob@example.com>", separator),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(
            parse_original_date("Date: Friday", separator),
            "Mon, 1 Jan 2024"
        );
        assert_eq!(
            parse_original_from("prefix From: Jane Doe <jane@example.com>", ""),
            mailbox("Jane Doe", "jane@example.com")
        );
        assert_eq!(
            parse_original_from("No from", GMAIL_SEPARATOR),
            MailboxResult::default()
        );
        assert!(parse_original_to("Subject: x").is_empty());
        assert_eq!(
            parse_original_to("Subject: s\nSent: d\nCc: c@example.com\nTo: Bob <bob@example.com>"),
            [mailbox("Bob", "bob@example.com")]
        );
        assert_eq!(
            parse_original_cc("Subject: s\nSent: d\nCc: c@example.com"),
            [mailbox("", "c@example.com")]
        );
    }

    #[test]
    fn mailbox_and_subject_edges() {
        assert_eq!(parse_subject("Plain subject"), None);
        assert_eq!(
            parse_subject("Fwd: Plain subject").as_deref(),
            Some("Plain subject")
        );
        assert_eq!(parse_subject("Fwd:").as_deref(), Some(""));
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

    const OUTLOOK_THREAD: &str = "Can you help?

________________________________
From: Jane Doe <jane@example.com>
Sent: Tuesday, 2 January 2024 10:00
To: Ed <ed@example.com>
Subject: RE: Budget

Two questions, please.

Jane

________________________________
From: Ed <ed@example.com>
Sent: Monday, 1 January 2024 09:00
To: Jane Doe <jane@example.com>
Cc: Ann <ann@example.com>
Subject: Budget

Our pitch.
";

    #[test]
    fn a_forwarded_thread_is_the_message_forwarded_with_those_it_quotes() {
        let result = get_forwarded_metadata(OUTLOOK_THREAD, Some("FW: Budget"));

        assert_eq!(result.message, "Can you help?");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(result.email.date, "Tuesday, 2 January 2024 10:00");
        assert_eq!(result.email.to, [mailbox("Ed", "ed@example.com")]);
        // The copied person is the quoted message's.
        assert!(result.email.cc.is_empty());
        assert_eq!(
            result.email.body,
            OUTLOOK_THREAD
                .split_once("RE: Budget")
                .expect("a subject")
                .1
                .trim()
        );
    }

    #[test]
    fn a_thread_of_from_lines_is_its_first_message() {
        // Outlook on a computer starts each message with its headers alone.
        let body = OUTLOOK_THREAD.replace(&"_".repeat(32), "");
        let result = get_forwarded_metadata(&body, Some("FW: Budget"));

        assert_eq!(result.message, "Can you help?");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert!(result.email.cc.is_empty());
        assert!(result.email.body.starts_with("Two questions, please."));
        assert!(result.email.body.ends_with("Our pitch."));
    }

    #[test]
    fn a_line_of_underscores_above_no_message_is_text() {
        let line = "_".repeat(32);
        let notice = format!("{line}\nThis email is confidential.");
        let forward = format!(
            "FYI\n\n{notice}\n\n{line}\nFrom: Jane <jane@example.com>\nTo: ed@example.com\n\
             Subject: Hello\n\nHi Ed,\n\n{notice}"
        );
        let result = get_forwarded_metadata(&forward, Some("FW: Hello"));

        assert_eq!(result.message, format!("FYI\n\n{notice}"));
        assert_eq!(result.email.from, mailbox("Jane", "jane@example.com"));
        assert_eq!(result.email.body, format!("Hi Ed,\n\n{notice}"));
        assert!(!get_forwarded_metadata(&format!("Hi,\n\n{notice}"), None).forwarded);
    }

    #[test]
    fn a_separator_below_a_note_names_the_sender() {
        let body = "FYI

On Mon, 1 Jan 2024, \"Jane Doe\" <jane@example.com> wrote:

    Hi Ed,

    From: Bob <bob@example.com>
    Sent: Sunday
    To: Jane Doe <jane@example.com>
    Subject: Budget

    Figures.
";
        let result = get_forwarded_metadata(body, Some("Fwd: Budget"));

        assert_eq!(result.message, "FYI");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(result.email.date, "Mon, 1 Jan 2024");
        assert!(result.email.to.is_empty());
        assert!(result.email.body.starts_with("Hi Ed,\n\nFrom: Bob"));
        assert!(result.email.body.ends_with("Figures."));
    }

    #[test]
    fn a_body_goes_on_past_a_line_that_reads_as_a_header() {
        let body = format!(
            "{GMAIL_SEPARATOR}\nFrom: jane@example.com\nDate: Monday\nSubject: Interview\n\
             To: ed@example.com\n\nHi,\nTo: the editor\n\nSubject: budget\nMore."
        );

        assert_eq!(
            get_forwarded_metadata(&body, None).email.body,
            "Hi,\nTo: the editor\n\nSubject: budget\nMore."
        );
    }

    #[test]
    fn a_subject_of_the_prefix_alone_is_a_forward() {
        for subject in ["Fwd:", "FW: "] {
            let result = get_forwarded_metadata(GMAIL_FORWARD, Some(subject));

            assert!(result.forwarded);
            assert_eq!(result.email.subject, "Original subject");
            assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        }
        let result = get_forwarded_metadata("See attached", Some("Fwd:"));
        assert!(result.forwarded);
        assert_eq!(result.email, OriginalMetadata::default());
    }

    #[test]
    fn many_separator_lines_parse_quickly() {
        let limit = Duration::from_secs(1);
        let line = "_".repeat(32);
        for body in [
            format!("{line}\nnotice\n").repeat(5_000),
            format!("{line}\nFrom: a@example.com\n").repeat(5_000),
        ] {
            assert!(elapsed(|| drop(get_forwarded_metadata(&body, Some("Fwd: x")))) < limit);
        }
    }

    #[test]
    fn a_subject_preprocessing_empties_counts_as_none() {
        let result = get_forwarded_metadata(GMAIL_FORWARD, Some("\u{0}"));

        assert!(result.forwarded);
        assert_eq!(result.email.subject, "Original subject");
    }
}
