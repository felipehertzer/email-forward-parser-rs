//! Read whole `.eml` messages: find the forwarded message in their body, or the message they
//! attach, and rebuild it as an `.eml` of its own.
//!
//! MIME is read with `mail-parser`. The client follows the Python package's `client.py`: the
//! same parts are read in the same order, and text is decoded with CPython's charset rules.
//! It follows the Python package from 0.2.4 on, which fixed what older ones got wrong:
//!
//! - An 8-bit body in a `&str` is read as written. 0.2.3 turned its non-ASCII characters into
//!   Latin-1 bytes and `\uXXXX` escapes first, so "café" read as "caf\u{FFFD}".
//! - A rebuilt message keeps a date that is not an RFC 5322 date (Gmail's "Mon, 1 Jan 2024 at
//!   12:00 PM"), where 0.2.3 wrote an empty `Date:` header.
//! - A non-ASCII address is written as it is, where 0.2.3's `formataddr()` raised.

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::{fs, io};

use mail_parser::{HeaderForm, HeaderValue, Message, MessageParser, MessagePart, PartKind};

use crate::forward_parser::{self, ForwardMetadata, MailboxResult, OriginalMetadata};
use crate::regexs::py_strip;
use crate::utils::py_splitlines;
use crate::{charset, header};

/// What [`EmailParserClient::get_original_eml`] returns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OriginalEml {
    /// Whether the message was found to be forwarded.
    pub forward: bool,
    /// The original message as `.eml` text: rebuilt from the forwarded message, the attached
    /// message, or the message itself.
    pub eml: String,
    /// The first address of the message's `From` header (its name when it has no address).
    pub send_to: String,
}

/// Reads whole `.eml` messages. See the [module documentation](self).
#[derive(Clone, Copy, Debug, Default)]
pub struct EmailParserClient;

impl EmailParserClient {
    pub fn new() -> Self {
        Self
    }

    /// The original message as `.eml` text.
    ///
    /// An attached message (`message/rfc822`, or an `.eml` file) is returned as it is.
    /// Otherwise a forwarded message is rebuilt from what its body says, with the message's
    /// HTML parts and attachments; a message that is neither is returned as it is.
    pub fn get_original_eml(&self, email: &str) -> OriginalEml {
        let message = parse(email);
        let root = message.root().root_part();
        let send_to = first_header_address(&root, "From");
        if let Some(attached) = eml_attachment(&root) {
            // As found: an attached message with LF line breaks, an ".eml" file as written.
            return OriginalEml {
                forward: false,
                eml: attached,
                send_to,
            };
        }
        let metadata = forwarded_metadata(&root);
        let eml = if metadata.forwarded {
            build_original_email(&metadata.email, &root)
        } else {
            normalize_line_breaks(email)
        };
        OriginalEml {
            forward: metadata.forwarded,
            eml,
            send_to,
        }
    }

    /// [`Self::get_original_eml`] of a UTF-8 file.
    pub fn get_original_eml_from_file(&self, path: impl AsRef<Path>) -> io::Result<OriginalEml> {
        Ok(self.get_original_eml(&fs::read_to_string(path)?))
    }

    /// The metadata of the original message.
    ///
    /// The forwarded message when the body holds one; else the attached message's, or the
    /// forwarded message inside it; else the message's own headers and body, with `forwarded`
    /// false.
    pub fn get_original_metadata(&self, email: &str) -> ForwardMetadata {
        let message = parse(email);
        let root = message.root().root_part();
        let metadata = forwarded_metadata(&root);
        if metadata.forwarded {
            return metadata;
        }
        let Some(attached) = eml_attachment(&root) else {
            return ForwardMetadata {
                forwarded: false,
                message: String::new(),
                email: message_metadata(&root),
            };
        };
        let attached_message = parse(&attached);
        let attached_root = attached_message.root().root_part();
        let attached_metadata = forwarded_metadata(&attached_root);
        if attached_metadata.forwarded {
            return attached_metadata;
        }
        ForwardMetadata {
            forwarded: false,
            message: String::new(),
            email: message_metadata(&attached_root),
        }
    }

    /// [`Self::get_original_metadata`] of a UTF-8 file.
    pub fn get_original_metadata_from_file(
        &self,
        path: impl AsRef<Path>,
    ) -> io::Result<ForwardMetadata> {
        Ok(self.get_original_metadata(&fs::read_to_string(path)?))
    }
}

/// The message, with each header block (the message's and each part's) ending where Python's
/// parser ends it.
///
/// Python's feed parser reads headers until a line that is neither a header ("Name:", a
/// continuation, a "From " line) nor blank; that line starts the body. `mail-parser` reads on
/// past such a line, so a blank line is put before it and the message parsed again. A block
/// decides the structure inside its part, so the blocks inside wait for the next pass.
fn parse(email: &str) -> Message<'static> {
    let parser = MessageParser::new();
    let mut message = parser.parse(email).unwrap_or_default().into_owned();
    loop {
        let ends = early_header_ends(&message);
        if ends.is_empty() {
            return message;
        }
        let raw = message.raw();
        let mut fixed = Vec::with_capacity(raw.len() + ends.len());
        let mut copied = 0;
        for end in ends {
            fixed.extend_from_slice(&raw[copied..end]);
            fixed.push(b'\n');
            copied = end;
        }
        fixed.extend_from_slice(&raw[copied..]);
        message = parser.parse_owned(fixed).unwrap_or_default();
    }
}

/// The offsets, in order, of the lines that end a header block of the message early in Python's
/// parser. Only the outermost of the parts inside one another is given.
fn early_header_ends(message: &Message<'_>) -> Vec<usize> {
    let raw = message.raw();
    let base = raw.as_ptr() as usize;
    // Where a slice stands in this text: a message inside a transfer-encoded part has its own
    // buffer.
    let range = |slice: &[u8]| {
        let start = (slice.as_ptr() as usize).checked_sub(base)?;
        let end = start.checked_add(slice.len())?;
        (end <= raw.len()).then_some(start..end)
    };
    let mut blocks: Vec<_> = message
        .parts()
        .filter_map(|part| {
            let headers = part.raw_headers();
            let start = range(headers)?.start;
            let line = python_header_end(std::str::from_utf8(headers).ok()?)?;
            Some((start + line, range(part.raw())?.end))
        })
        .collect();
    blocks.sort_unstable();
    let mut ends = Vec::with_capacity(blocks.len());
    let mut inside = 0;
    for (line, end) in blocks {
        if line >= inside {
            ends.push(line);
            inside = end;
        }
    }
    ends
}

/// Where Python's parser ends a header block early: the offset of the first line that is
/// neither a header nor blank, when one comes before the blank line.
fn python_header_end(block: &str) -> Option<usize> {
    let is_header = |line: &str| {
        line.starts_with("From ")
            || line.starts_with([' ', '\t'])
            || line.find(':').is_some_and(|colon| {
                line[..colon]
                    .bytes()
                    .all(|byte| matches!(byte, 0x21..=0x39 | 0x3B..=0x7E))
            })
    };
    let mut start = 0;
    while start < block.len() {
        let end = block[start..]
            .find(['\r', '\n'])
            .map_or(block.len(), |end| start + end);
        let line = &block[start..end];
        if line.is_empty() {
            return None;
        }
        if !is_header(line) {
            return Some(start);
        }
        start = end
            + if block[end..].starts_with("\r\n") {
                2
            } else {
                1
            };
    }
    None
}

/// The message's parts in the order Python's `Message.walk()` yields them: each part, then the
/// parts inside it, an attached message's included.
fn walk<'m>(part: &MessagePart<'m>) -> Vec<MessagePart<'m>> {
    let mut parts = vec![*part];
    match part.kind() {
        PartKind::Multipart => parts.extend(part.children().flat_map(|child| walk(&child))),
        PartKind::Message(nested) => parts.extend(walk(&nested.root_part())),
        _ => {}
    }
    parts
}

/// Python's `is_multipart()`: a multipart, or a message that attaches one.
fn is_multipart(part: &MessagePart<'_>) -> bool {
    matches!(part.kind(), PartKind::Multipart | PartKind::Message(_))
}

/// A part's first Content-Type or Content-Disposition, parsed: Python reads the first of each,
/// where `mail-parser`'s own accessors read the last.
struct ContentHeader {
    /// The type ("text", "multipart") or disposition ("attachment"), in lowercase.
    kind: String,
    subtype: Option<String>,
    params: Vec<(String, String)>,
}

impl ContentHeader {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(param, _)| param == name)
            .map(|(_, value)| value.as_str())
    }
}

fn content_header(part: &MessagePart<'_>, name: &str) -> Option<ContentHeader> {
    let raw = raw_header(part, name)?;
    let parsed = HeaderForm::ContentType.parse(raw.as_bytes());
    let HeaderValue::ContentType(content_type) = parsed.value() else {
        return None;
    };
    Some(ContentHeader {
        kind: content_type.ctype().to_lowercase(),
        subtype: content_type.subtype().map(str::to_lowercase),
        params: content_type
            .attributes()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
    })
}

/// Python's `get_content_type()`: "maintype/subtype" in lowercase, "text/plain" for a part
/// without a valid one ("message/rfc822" inside a multipart/digest).
fn content_type(part: &MessagePart<'_>) -> String {
    match content_header(part, "Content-Type") {
        Some(ContentHeader {
            kind,
            subtype: Some(subtype),
            ..
        }) => format!("{kind}/{subtype}"),
        Some(_) => "text/plain".to_owned(),
        None if part
            .parent()
            .is_some_and(|parent| content_type(&parent) == "multipart/digest") =>
        {
            "message/rfc822".to_owned()
        }
        None => "text/plain".to_owned(),
    }
}

/// The charset parameter of the part's Content-Type. A bare "charset" (no "=") is "", as
/// Python's `get_param()` reads it.
fn content_charset(part: &MessagePart<'_>) -> Option<String> {
    if let Some(charset) = content_header(part, "Content-Type")?.param("charset") {
        return Some(charset.to_owned());
    }
    let raw = raw_header(part, "Content-Type")?;
    raw.split(';')
        .skip(1)
        .any(|param| py_strip(param).eq_ignore_ascii_case("charset"))
        .then(String::new)
}

/// Python's `get_content_disposition()`: the disposition in lowercase.
fn content_disposition(part: &MessagePart<'_>) -> Option<String> {
    content_header(part, "Content-Disposition").map(|disposition| disposition.kind)
}

/// Python's `get_filename()`: the disposition's filename, else the type's name, stripped.
fn filename(part: &MessagePart<'_>) -> Option<String> {
    let from_disposition = content_header(part, "Content-Disposition")
        .and_then(|header| header.param("filename").map(str::to_owned));
    from_disposition
        .or_else(|| {
            content_header(part, "Content-Type")
                .and_then(|header| header.param("name").map(str::to_owned))
        })
        .map(|name| py_strip(&name).to_owned())
}

/// The transfer encoding of the part's first Content-Transfer-Encoding, as Python's header
/// class reads it: its first token, in lowercase; "7bit" without one.
fn transfer_encoding(part: &MessagePart<'_>) -> String {
    let Some(raw) = raw_header(part, "Content-Transfer-Encoding") else {
        return "7bit".to_owned();
    };
    let value = header::unfold(&raw);
    let value = value.trim_start_matches(crate::regexs::is_py_space);
    let token_end = value
        .find(|c: char| crate::regexs::is_py_space(c) || "()<>@,:;\\\"[]/?=".contains(c))
        .unwrap_or(value.len());
    if token_end == 0 {
        return "7bit".to_owned();
    }
    value[..token_end].to_lowercase()
}

/// The part's body with its transfer encoding undone, as Python's `get_payload(decode=True)`:
/// quoted-printable by `binascii.a2b_qp()`, base64 by `_encoded_words.decode_b()` on the lines
/// joined. Any other encoding (uuencode included) is read as written.
fn transfer_decoded<'m>(part: &MessagePart<'m>) -> (Cow<'m, [u8]>, bool) {
    let raw = part.raw_body();
    match transfer_encoding(part).as_str() {
        "quoted-printable" => (Cow::Owned(a2b_qp(raw)), true),
        "base64" => {
            let joined: Vec<u8> = raw
                .iter()
                .copied()
                .filter(|&byte| byte != b'\r' && byte != b'\n')
                .collect();
            (Cow::Owned(header::decode_b(&joined)), true)
        }
        _ => (Cow::Borrowed(raw), false),
    }
}

/// CPython's `binascii.a2b_qp()`: "=XX" is the byte 0xXX, "==" is "=", "=" before a line break
/// joins the lines, and an "=" that starts none of these is kept.
fn a2b_qp(data: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(data.len());
    let mut index = 0;
    while index < data.len() {
        if data[index] != b'=' {
            decoded.push(data[index]);
            index += 1;
            continue;
        }
        index += 1;
        match data.get(index) {
            None => break,
            Some(b'\n') => index += 1,
            Some(b'\r') => {
                while index < data.len() && data[index] != b'\n' {
                    index += 1;
                }
                index = (index + 1).min(data.len());
            }
            Some(b'=') => {
                decoded.push(b'=');
                index += 1;
            }
            Some(&high) => match (
                char::from(high).to_digit(16),
                data.get(index + 1)
                    .and_then(|&low| char::from(low).to_digit(16)),
            ) {
                (Some(high), Some(low)) => {
                    decoded.push(u8::try_from(high * 16 + low).expect("two hex digits"));
                    index += 2;
                }
                _ => decoded.push(b'='),
            },
        }
    }
    decoded
}

/// The raw value of a part's first header with the name (Python's `Message.get()` reads the
/// first one).
fn raw_header<'m>(part: &MessagePart<'m>, name: &str) -> Option<Cow<'m, str>> {
    part.headers()
        .all(name)
        .next()
        .map(|header| String::from_utf8_lossy(header.raw_value()))
}

/// `str()` of an unstructured header, as Python's `policy.default` decodes it; "" when the
/// part has none.
fn header_text(part: &MessagePart<'_>, name: &str) -> String {
    raw_header(part, name)
        .map(|raw| header::unstructured(&raw))
        .unwrap_or_default()
}

/// `str()` of a Date header, as Python's `policy.default` reads it; "" when the part has none.
fn header_date(part: &MessagePart<'_>, name: &str) -> String {
    raw_header(part, name)
        .map(|raw| header::date(&raw))
        .unwrap_or_default()
}

/// What an empty angle address ("<>") reads as, so that its mailbox keeps the name before it.
const EMPTY_ADDRESS: &str = "empty-address@empty-address.invalid";

/// An address header without its comments, which Python's address parser skips (each becomes
/// a space), and with each empty angle address ("<>") as [`EMPTY_ADDRESS`]. Quoted strings are
/// kept as they are.
fn prepare_address_header(raw: &str) -> String {
    let mut prepared = String::with_capacity(raw.len());
    let (mut depth, mut quoted) = (0usize, false);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if depth > 0 => {
                chars.next();
            }
            '\\' => {
                prepared.push(c);
                prepared.extend(chars.next());
            }
            '(' if !quoted => {
                if depth == 0 {
                    prepared.push(' ');
                }
                depth += 1;
            }
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '"' => {
                quoted = !quoted;
                prepared.push(c);
            }
            '<' if !quoted && chars.peek() == Some(&'>') => {
                chars.next();
                prepared.push_str(&format!("<{EMPTY_ADDRESS}>"));
            }
            _ => prepared.push(c),
        }
    }
    prepared
}

/// An address as Python writes it again (`headerregistry.Address.addr_spec`): a local part
/// with a special character or a blank, and not already quoted, is quoted.
fn python_addr_spec(address: &str) -> Cow<'_, str> {
    let Some((local, domain)) = address.rsplit_once('@') else {
        return Cow::Borrowed(address);
    };
    let quoted = local.len() >= 2 && local.starts_with('"') && local.ends_with('"');
    if quoted
        || !local.contains([
            '(', ')', '<', '>', '@', ',', ':', ';', '\\', '"', '[', ']', ' ', '\t',
        ])
    {
        return Cow::Borrowed(address);
    }
    let escaped = local.replace('\\', "\\\\").replace('"', "\\\"");
    Cow::Owned(format!("\"{escaped}\"@{domain}"))
}

/// The number of "@" outside quoted strings.
fn unquoted_at_signs(address: &str) -> usize {
    let mut quoted = false;
    address
        .chars()
        .filter(|&c| {
            if c == '"' {
                quoted = !quoted;
            }
            c == '@' && !quoted
        })
        .count()
}

/// The mailboxes of an address header, as the Python client reads them through
/// `email.utils.getaddresses()`:
///
/// - a mailbox with no address gives its text as the address, which `prepare_mailbox` moves
///   to the name, while one with an empty angle address ("Name <>") gives no name either;
/// - an address with a domain literal ("a@[1.2.3.4]") or two "@" gives nothing;
/// - mailboxes with no name and no address are left out.
fn header_mailboxes(part: &MessagePart<'_>, name: &str) -> Vec<MailboxResult> {
    let Some(raw) = raw_header(part, name) else {
        return Vec::new();
    };
    let prepared = prepare_address_header(&raw);
    let parsed = HeaderForm::Addresses.parse(prepared.as_bytes());
    let HeaderValue::Address(addresses) = parsed.value() else {
        return Vec::new();
    };
    let pairs: Vec<(&str, Cow<'_, str>)> = addresses
        .mailboxes()
        .map(|mailbox| {
            (
                mailbox.name().unwrap_or_default(),
                mailbox.address().unwrap_or_default(),
            )
        })
        .filter(|(_, address)| !address.contains('[') && unquoted_at_signs(address) <= 1)
        .map(|(name, address)| match address {
            EMPTY_ADDRESS => (name, Cow::Borrowed("")),
            "" => ("", Cow::Borrowed(name)),
            _ => (name, python_addr_spec(address)),
        })
        .filter(|(name, address)| !name.is_empty() || !address.is_empty())
        .collect();
    // Python's email package refuses a display name with a line break in it, and then reads
    // every name of the header with its whitespace runs as single spaces.
    let collapse = pairs.iter().any(|(name, _)| name.contains(['\r', '\n']));
    pairs
        .into_iter()
        .map(|(name, address)| {
            let name = if collapse {
                name.split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                name.to_owned()
            };
            forward_parser::prepare_mailbox(&name, &address)
        })
        .collect()
}

fn first_header_address(part: &MessagePart<'_>, name: &str) -> String {
    header_mailboxes(part, name)
        .into_iter()
        .next()
        .map(|mailbox| {
            if mailbox.address.is_empty() {
                mailbox.name
            } else {
                mailbox.address
            }
        })
        .unwrap_or_default()
}

/// The forwarded message the message's body and subject describe.
fn forwarded_metadata(root: &MessagePart<'_>) -> ForwardMetadata {
    let body = body(root);
    let subject = header_text(root, "Subject");
    let subject = (!subject.is_empty()).then(|| py_strip(&subject));
    forward_parser::get_forwarded_metadata(py_strip(&body), subject)
}

/// The message's text: its first `text/plain` part that is not an attachment.
fn body(root: &MessagePart<'_>) -> String {
    if !is_multipart(root) {
        return part_text(root);
    }
    walk(root)
        .into_iter()
        .filter(|part| !is_multipart(part))
        .find(|part| {
            content_type(part) == "text/plain"
                && content_disposition(part).as_deref() != Some("attachment")
        })
        .map(|part| part_text(&part))
        .unwrap_or_default()
}

/// A part's content as text, as Python's `get_content()` and the client's fallbacks give it.
///
/// A text part decodes with its charset (US-ASCII without one), another part with its charset
/// or UTF-8; a charset Python does not know decodes as UTF-8. A part without transfer encoding
/// that is not ASCII is already text and is kept as written.
fn part_text(part: &MessagePart<'_>) -> String {
    let (content, transfer_encoded) = transfer_decoded(part);
    if !transfer_encoded && !content.is_ascii() {
        return String::from_utf8_lossy(&content).into_owned();
    }
    let charset = match content_charset(part) {
        None if content_type(part).starts_with("text/") => "ascii".to_owned(),
        charset => charset.unwrap_or_else(|| "utf-8".to_owned()),
    };
    charset::decode(&charset, &content)
        .unwrap_or_else(|| String::from_utf8_lossy(&content))
        .into_owned()
}

/// The first attached message: a `message/rfc822` part, or an `application/octet-stream` part
/// whose file name ends in ".eml".
fn eml_attachment(root: &MessagePart<'_>) -> Option<String> {
    for part in walk(root) {
        match content_type(&part).as_str() {
            // Python's parser reads an attached message as written, whatever its transfer
            // encoding says, and writes it again with LF line breaks (`as_string()`).
            "message/rfc822" => {
                let attached = normalize_line_breaks(&String::from_utf8_lossy(part.raw_body()));
                if !attached.is_empty() {
                    return Some(attached);
                }
            }
            "application/octet-stream"
                if filename(&part).is_some_and(|name| name.to_lowercase().ends_with(".eml")) =>
            {
                let (content, _) = transfer_decoded(&part);
                let charset = content_charset(&part).unwrap_or_else(|| "utf-8".to_owned());
                let attached = charset::decode(&charset, &content)
                    .unwrap_or_else(|| String::from_utf8_lossy(&content))
                    .into_owned();
                // Python returns the first ".eml" file, even an empty one.
                return (!attached.is_empty()).then_some(attached);
            }
            _ => {}
        }
    }
    None
}

/// The metadata a message that is not forwarded gives about itself.
fn message_metadata(root: &MessagePart<'_>) -> OriginalMetadata {
    OriginalMetadata {
        date: py_strip(&header_date(root, "Date")).to_owned(),
        subject: py_strip(&header_text(root, "Subject")).to_owned(),
        body: py_strip(&body(root)).to_owned(),
        from: header_mailboxes(root, "From")
            .into_iter()
            .next()
            .unwrap_or_default(),
        to: header_mailboxes(root, "To"),
        cc: header_mailboxes(root, "Cc"),
    }
}

/// Text with every CRLF and lone CR as LF, the line break Python writes a message with.
fn normalize_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The forwarded message as an `.eml`: its headers and body, and, when the message is a
/// multipart, its parts other than the text body (HTML, attachments), as Python's
/// `_build_original_email()` picks them.
fn build_original_email(metadata: &OriginalMetadata, root: &MessagePart<'_>) -> String {
    let headers = original_headers(metadata);
    let body = &metadata.body;
    if !is_multipart(root) {
        let mut eml = headers;
        // Python's set_content(): 7bit when it can be, else base64, with a last line break.
        let text = if body.ends_with('\n') {
            body.clone()
        } else {
            format!("{body}\n")
        };
        let seven_bit = text.is_ascii() && text.lines().all(|line| line.len() <= 78);
        eml.push_str("Content-Type: text/plain; charset=\"utf-8\"\n");
        if seven_bit {
            eml.push_str("Content-Transfer-Encoding: 7bit\nMIME-Version: 1.0\n\n");
            eml.push_str(&text);
        } else {
            eml.push_str("Content-Transfer-Encoding: base64\nMIME-Version: 1.0\n\n");
            eml.push_str(&base64_lines(text.as_bytes()));
        }
        return eml;
    }

    let mut parts = vec![format!(
        "Content-Type: text/plain; charset=\"utf-8\"\nMIME-Version: 1.0\nContent-Transfer-Encoding: base64\n\n{}",
        base64_lines(body.as_bytes())
    )];
    let mut pending: std::collections::VecDeque<MessagePart<'_>> = match root.kind() {
        PartKind::Message(nested) => [nested.root_part()].into(),
        _ => root.children().collect(),
    };
    while let Some(part) = pending.pop_front() {
        let ctype = content_type(&part);
        let disposition = part
            .headers()
            .all("Content-Disposition")
            .next()
            .map(|header| String::from_utf8_lossy(header.raw_value()).into_owned());
        if ctype == "text/plain" && !disposition.is_some_and(|value| value.contains("attachment")) {
            continue;
        }
        if matches!(ctype.split_once('/'), Some((_, "related" | "alternative"))) {
            pending.extend(part.children());
            continue;
        }
        parts.push(normalize_line_breaks(&String::from_utf8_lossy(part.raw())));
    }
    let boundary = boundary(&parts);
    let mut eml =
        format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\nMIME-Version: 1.0\n");
    eml.push_str(&headers);
    eml.push('\n');
    for part in &parts {
        eml.push_str(&format!("--{boundary}\n{part}"));
        if !part.ends_with('\n') {
            eml.push('\n');
        }
        eml.push('\n');
    }
    eml.push_str(&format!("--{boundary}--\n"));
    eml
}

/// The Date, From, Subject, To and CC headers of the rebuilt message.
fn original_headers(metadata: &OriginalMetadata) -> String {
    let mut headers = String::new();
    let mut add = |name: &str, value: String| {
        headers.push_str(&fold(name, &value));
    };
    if !metadata.date.is_empty() {
        // A Date header holds no encoded word: a date that is not ASCII is written as UTF-8
        // (RFC 6532), as an address is.
        add("Date", one_line(&metadata.date));
    }
    let from = format_addresses(std::slice::from_ref(&metadata.from));
    if !from.is_empty() {
        add("From", from);
    }
    if !metadata.subject.is_empty() {
        add("Subject", encode_text(&one_line(&metadata.subject)));
    }
    let to = format_addresses(&metadata.to);
    if !to.is_empty() {
        add("To", to);
    }
    if !metadata.cc.is_empty() {
        add("CC", format_addresses(&metadata.cc));
    }
    headers
}

/// Parsed values come from message text, which may hold any Unicode line break (for example
/// U+2028); a header value is one line.
fn one_line(value: &str) -> String {
    py_splitlines(value).join(" ")
}

/// The mailboxes as a header value, as Python's `formataddr()` writes each.
fn format_addresses(mailboxes: &[MailboxResult]) -> String {
    let mut formatted = Vec::new();
    for mailbox in mailboxes {
        let name = one_line(py_strip(&mailbox.name));
        let address = one_line(py_strip(&mailbox.address));
        if !address.is_empty() {
            if name.is_empty() {
                formatted.push(address);
            } else if !name.is_ascii() {
                formatted.push(format!("{} <{address}>", encode_words(&name)));
            } else if name.contains([
                '(', ')', '<', '>', '[', ']', ':', ';', '@', '\\', ',', '.', '"',
            ]) {
                let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
                formatted.push(format!("\"{escaped}\" <{address}>"));
            } else {
                formatted.push(format!("{name} <{address}>"));
            }
        } else if !name.is_empty() {
            formatted.push(quote_name(&name));
        }
    }
    formatted.join(", ")
}

/// A name without an address, quoted as `formataddr()` quotes a name, so the header holds one
/// name: "Smith, John" would otherwise be two mailboxes, and "(...)" a comment. It is written
/// as it is otherwise, as UTF-8 when it is not ASCII: no encoded word stands for an address.
fn quote_name(name: &str) -> String {
    if name.contains([
        '(', ')', '<', '>', '[', ']', ':', ';', '@', '\\', ',', '.', '"',
    ]) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
    }
}

/// Unstructured header text, with RFC 2047 encoded words when it is not ASCII.
fn encode_text(value: &str) -> String {
    if value.is_ascii() {
        value.to_owned()
    } else {
        encode_words(value)
    }
}

/// Text as UTF-8 "Q" encoded words of at most 75 characters each, separated by spaces.
fn encode_words(text: &str) -> String {
    const PREFIX: &str = "=?utf-8?q?";
    const SUFFIX: &str = "?=";
    let mut words = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        let mut encoded = String::new();
        let mut buffer = [0; 4];
        for &byte in c.encode_utf8(&mut buffer).as_bytes() {
            match byte {
                b' ' => encoded.push('_'),
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'!' | b'*' | b'+' | b'-' | b'/' => {
                    encoded.push(char::from(byte));
                }
                _ => encoded.push_str(&format!("={byte:02X}")),
            }
        }
        if !word.is_empty() && PREFIX.len() + word.len() + encoded.len() + SUFFIX.len() > 75 {
            words.push(format!("{PREFIX}{word}{SUFFIX}"));
            word.clear();
        }
        word.push_str(&encoded);
    }
    if !word.is_empty() {
        words.push(format!("{PREFIX}{word}{SUFFIX}"));
    }
    words.join(" ")
}

/// A header line, folded at spaces to lines of 78 characters where it can be.
fn fold(name: &str, value: &str) -> String {
    let mut folded = format!("{name}:");
    let mut line_length = folded.len();
    for (index, word) in value.split(' ').enumerate() {
        if index > 0 && line_length + 1 + word.len() > 78 {
            folded.push_str("\n ");
            line_length = 1;
        } else {
            folded.push(' ');
            line_length += 1;
        }
        folded.push_str(word);
        line_length += word.len();
    }
    folded.push('\n');
    folded
}

/// Base64 in lines of 76 characters, each ending in a line break.
fn base64_lines(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk.iter().enumerate().fold(0u32, |acc, (index, &byte)| {
            acc | (u32::from(byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= chunk.len() {
                encoded.push(char::from(
                    ALPHABET[(triple >> (18 - 6 * index) & 0x3F) as usize],
                ));
            } else {
                encoded.push('=');
            }
        }
    }
    let mut lines = String::with_capacity(encoded.len() + encoded.len() / 76 + 1);
    for line in encoded.as_bytes().chunks(76) {
        lines.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        lines.push('\n');
    }
    lines
}

/// A multipart boundary in Python's form that no part contains.
fn boundary(parts: &[String]) -> String {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    let mut seed = hasher.finish();
    loop {
        let boundary = format!("==============={:019}==", seed % 10_000_000_000_000_000_000);
        if !parts.iter().any(|part| part.contains(&boundary)) {
            return boundary;
        }
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const PLAIN_FORWARD: &str = include_str!("../tests/fixtures/plain_forward.eml");
    const ATTACHED_MESSAGE: &str = include_str!("../tests/fixtures/attached_message.eml");
    const MULTIPART_FORWARD: &str = include_str!("../tests/fixtures/multipart_forward.eml");

    fn mailbox(name: &str, address: &str) -> MailboxResult {
        MailboxResult::new(name, address)
    }

    fn root_of<'m>(message: &'m Message<'_>) -> MessagePart<'m> {
        message.root().root_part()
    }

    #[test]
    fn get_original_eml_rebuilds_forwarded_plain_text_message() {
        let data = EmailParserClient::new().get_original_eml(PLAIN_FORWARD);
        let original = parse(&data.eml);
        let root = root_of(&original);

        assert!(data.forward);
        assert_eq!(data.send_to, "forwarder@example.com");
        assert_eq!(header_text(&root, "Subject"), "Original subject");
        assert_eq!(
            header_mailboxes(&root, "From"),
            [mailbox("Jane Doe", "jane@example.com")]
        );
        assert_eq!(
            header_mailboxes(&root, "To"),
            [mailbox("Bob", "bob@example.com")]
        );
        assert_eq!(
            header_mailboxes(&root, "CC"),
            [mailbox("Copy", "copy@example.com")]
        );
        assert_eq!(py_strip(&body(&root)), "Original body.");
        // Gmail's date is no RFC 5322 date, and is kept as written.
        assert!(data.eml.starts_with("Date: Mon, 1 Jan 2024 at 12:00 PM\n"));
    }

    #[test]
    fn get_original_metadata_decodes_quoted_printable_plain_text() {
        let raw = "From: Forwarder <forwarder@example.com>
To: parser@example.com
Subject: Fwd: Original subject
MIME-Version: 1.0
Content-Type: text/plain; charset=\"utf-8\"
Content-Transfer-Encoding: quoted-printable

Hi=0A=0A---------- Forwarded message ---------=0AFrom: Jane Doe <jane@example.c=
om>=0ADate: Mon, 1 Jan 2024 at 12:00 PM=0ASubject: Original subject=0ATo: Bob=
 <bob@example.com>=0A=0AOriginal caf=C3=A9 body.=0A
";
        let result = EmailParserClient::new().get_original_metadata(raw);

        assert!(result.forwarded);
        assert_eq!(result.email.body, "Original café body.");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
    }

    #[test]
    fn eight_bit_text_in_a_str_is_read_as_written() {
        let raw = "From: F <f@example.com>\nSubject: Fwd: x\nMIME-Version: 1.0\n\
                   Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: 8bit\n\n\
                   note\n\n---------- Forwarded message ---------\nFrom: Jörg <j@example.com>\n\
                   Subject: x\n\ncafé €\n";
        let result = EmailParserClient::new().get_original_metadata(raw);

        assert_eq!(result.email.body, "café €");
        assert_eq!(result.email.from, mailbox("Jörg", "j@example.com"));
    }

    #[test]
    fn get_original_metadata_from_file_uses_same_parser_path() {
        let path = std::env::temp_dir().join(format!("efp-{}.eml", std::process::id()));
        fs::write(&path, PLAIN_FORWARD).expect("write");

        let result = EmailParserClient::new().get_original_metadata_from_file(&path);
        fs::remove_file(&path).expect("remove");
        let result = result.expect("read");

        assert!(result.forwarded);
        assert_eq!(result.email.subject, "Original subject");
        assert_eq!(result.email.body, "Original body.");
    }

    #[test]
    fn get_original_metadata_for_non_forwarded_message_uses_message_headers() {
        let raw = "From: Jane Doe <jane@example.com>\nTo: Bob <bob@example.com>\n\
                   Cc: Copy <copy@example.com>\nSubject: Plain subject\n\
                   Date: Mon, 1 Jan 2024 12:00:00 +0000\n\
                   Content-Type: text/plain; charset=\"utf-8\"\n\nPlain body.\n";
        let result = EmailParserClient::new().get_original_metadata(raw);

        assert!(!result.forwarded);
        assert_eq!(result.email.subject, "Plain subject");
        // As Python's Date header gives it: parsed and written again.
        assert_eq!(result.email.date, "Mon, 01 Jan 2024 12:00:00 +0000");
        assert_eq!(result.email.body, "Plain body.");
        assert_eq!(result.email.from, mailbox("Jane Doe", "jane@example.com"));
        assert_eq!(result.email.to, [mailbox("Bob", "bob@example.com")]);
        assert_eq!(result.email.cc, [mailbox("Copy", "copy@example.com")]);
    }

    #[test]
    fn get_original_eml_returns_attached_message_when_present() {
        let client = EmailParserClient::new();
        let data = client.get_original_eml(ATTACHED_MESSAGE);
        let metadata = client.get_original_metadata(ATTACHED_MESSAGE);

        assert!(!data.forward);
        assert_eq!(data.send_to, "forwarder@example.com");
        assert!(data.eml.contains("Subject: Attached subject"));
        assert!(!metadata.forwarded);
        assert_eq!(metadata.email.subject, "Attached subject");
        assert_eq!(metadata.email.body, "Attached body.");
        assert_eq!(metadata.email.from, mailbox("Jane Doe", "jane@example.com"));
    }

    #[test]
    fn client_rebuilds_forwarded_multipart_message_with_cc_and_extra_parts() {
        let data = EmailParserClient::new().get_original_eml(MULTIPART_FORWARD);
        let rebuilt = parse(&data.eml);
        let texts: Vec<String> = walk(&root_of(&rebuilt))
            .iter()
            .filter(|part| !is_multipart(part) && content_type(part).starts_with("text/"))
            .map(part_text)
            .collect();

        assert!(data.forward);
        assert!(data.eml.contains("copy@example.com"));
        assert!(texts.iter().any(|text| text.contains("forwarded html")));
        assert!(texts.iter().any(|text| text.contains("alternative html")));
        assert!(!texts.iter().any(|text| text.contains("alternative plain")));
        assert!(data.eml.contains("attachment; filename=\"note.txt\""));
        assert_eq!(py_strip(&texts[0]), "Original body.");
    }

    #[test]
    fn non_forwarded_message_is_returned_with_its_sender() {
        let raw = "From: Plain <plain@example.com>\r\nTo: parser@example.com\r\nSubject: Plain\r\n\r\nPlain body.\r\n";
        let data = EmailParserClient::new().get_original_eml(raw);

        assert!(!data.forward);
        assert_eq!(data.send_to, "plain@example.com");
        assert_eq!(data.eml, raw.replace("\r\n", "\n"));
    }

    #[test]
    fn a_from_whose_encoded_name_decodes_to_a_line_break_is_read() {
        let raw = "From: =?utf-8?q?Jane=0D=0ABcc=3A_evil=40example=2Ecom?= <jane@example.com>\n\
                   To: =?utf-8?q?Bob=0A?= <bob@example.com>, Ann <ann@example.com>\n\
                   Subject: Hello\n\nNo forward here.\n";
        let client = EmailParserClient::new();

        let metadata = client.get_original_metadata(raw);
        assert!(!metadata.forwarded);
        assert_eq!(
            metadata.email.from,
            mailbox("Jane Bcc: evil@example.com", "jane@example.com")
        );
        assert_eq!(
            metadata.email.to,
            [
                mailbox("Bob", "bob@example.com"),
                mailbox("Ann", "ann@example.com")
            ]
        );
        let original = client.get_original_eml(raw);
        assert_eq!(original.send_to, "jane@example.com");
        assert!(
            original
                .eml
                .starts_with(raw.lines().next().expect("a line"))
        );
    }

    #[test]
    fn line_breaks_inside_parsed_values_never_reach_rebuilt_headers() {
        let body = "hi\n\n---------- Forwarded message ---------\nFrom: Jane <jane@example.com>\n\
                    Date: Mon\rBcc: evil@example.com\nSubject: s\u{2028}more\nTo: bob@example.com\n\nbody\n";
        let raw = format!(
            "From: Forwarder <forwarder@example.com>\nMIME-Version: 1.0\nContent-Type: text/plain; charset=utf-8\n\
             Content-Transfer-Encoding: base64\n\n{}",
            base64_lines(body.as_bytes())
        );
        let client = EmailParserClient::new();

        let metadata = client.get_original_metadata(&raw);
        assert_eq!(metadata.email.date, "Mon");
        assert_eq!(metadata.email.subject, "s\u{2028}more");
        let eml = client.get_original_eml(&raw).eml;
        assert!(!eml.contains("Bcc"));
        assert!(eml.contains("Subject: s more\n"));
    }

    #[test]
    fn unknown_part_charset_falls_back_to_utf8() {
        let body = "note\n\n---------- Forwarded message ---------\nFrom: Jane <jane@example.com>\nSubject: s\n\ncafé";
        let raw = format!(
            "From: Forwarder <forwarder@example.com>\nSubject: Fwd: hi\nMIME-Version: 1.0\n\
             Content-Type: text/plain; charset=\"unknown-8bit\"\nContent-Transfer-Encoding: base64\n\n{}",
            base64_lines(body.as_bytes())
        );
        let client = EmailParserClient::new();

        assert_eq!(client.get_original_metadata(&raw).email.body, "café");
        assert!(client.get_original_eml(&raw).forward);
    }

    #[test]
    fn helpers_cover_empty_headers_and_non_text_multipart() {
        let html_only = "Content-Type: multipart/mixed; boundary=\"b\"\n\n--b\nContent-Type: text/html\n\n<p>html only</p>\n--b--\n";
        let message = parse(html_only);

        assert_eq!(body(&root_of(&message)), "");
        assert!(
            !EmailParserClient::new()
                .get_original_metadata("Content-Type: text/plain\n\nnot forwarded\n")
                .forwarded
        );
        assert_eq!(
            format_addresses(&[mailbox("Undisclosed", "")]),
            "Undisclosed"
        );
        assert_eq!(format_addresses(&[MailboxResult::default()]), "");
        assert_eq!(
            format_addresses(&[mailbox("Müller, Hans", "")]),
            "\"Müller, Hans\""
        );
        assert_eq!(
            format_addresses(&[mailbox("Say \"hi\" \\ (x)", "")]),
            r#""Say \"hi\" \\ (x)""#
        );
        assert_eq!(
            format_addresses(&[mailbox("Doe, Jane", "j@example.com")]),
            "\"Doe, Jane\" <j@example.com>"
        );
        assert_eq!(
            format_addresses(&[mailbox("Jörg", "j@example.com")]),
            "=?utf-8?q?J=C3=B6rg?= <j@example.com>"
        );
    }

    #[test]
    fn address_headers_read_as_the_python_client_reads_them() {
        // Expected values from EmailParserClient._mailboxes_from_header() on CPython 3.15.
        for (header, mailboxes) in [
            ("John Smith", vec![mailbox("John Smith", "")]),
            ("Undisclosed recipients:;", vec![]),
            (
                "team: a@x.com, b@x.com;",
                vec![mailbox("", "a@x.com"), mailbox("", "b@x.com")],
            ),
            (
                "MAILER-DAEMON@x.com (Mail Delivery System)",
                vec![mailbox("", "MAILER-DAEMON@x.com")],
            ),
            (
                "a@x.com (Jane), Bob <b@x.com> (bobby)",
                vec![mailbox("", "a@x.com"), mailbox("Bob", "b@x.com")],
            ),
            (
                "\"Smith, John\" <j@x.com>, plain",
                vec![mailbox("Smith, John", "j@x.com"), mailbox("plain", "")],
            ),
            ("j@x.com <j@x.com>", vec![mailbox("", "j@x.com")]),
            (
                "=?utf-8?q?J=C3=B6rg?= <j@x.com>",
                vec![mailbox("Jörg", "j@x.com")],
            ),
            ("a@[1.2.3.4]", vec![]),
            ("(comment only)", vec![]),
            (
                "\"john doe\"@x.com",
                vec![mailbox("\"john doe\"@x.com", "")],
            ),
            ("X <a b@c.com>", vec![mailbox("\"a b\"@c.com", "")]),
            ("a@b@c.com", vec![]),
            (
                "\"Undisclosed\" <>, b@x.com",
                vec![mailbox("", ""), mailbox("", "b@x.com")],
            ),
            (
                "John <john@x.com>, \"Undisclosed\" <  >",
                vec![mailbox("John", "john@x.com"), mailbox("Undisclosed", "")],
            ),
        ] {
            let raw = format!("To: {header}\nSubject: x\n\nbody\n");
            let message = parse(&raw);
            assert_eq!(
                header_mailboxes(&root_of(&message), "To"),
                mailboxes,
                "{header}"
            );
        }
    }

    #[test]
    fn a_line_that_is_no_header_starts_the_body() {
        let raw =
            "From: a@example.com\nSubject: kept\nthis is no header\nTo: b@example.com\n\nrest\n";
        let message = parse(raw);
        let root = root_of(&message);

        assert_eq!(header_text(&root, "Subject"), "kept");
        assert!(header_mailboxes(&root, "To").is_empty());
        assert_eq!(
            body(&root),
            "this is no header\nTo: b@example.com\n\nrest\n"
        );
    }

    #[test]
    fn a_bare_charset_parameter_reads_as_utf8() {
        let raw = "Subject: x\nContent-Type: text/plain; charset\nContent-Transfer-Encoding: quoted-printable\n\ncaf=C3=A9\n";
        let message = parse(raw);

        assert_eq!(part_text(&root_of(&message)), "café\n");
    }

    #[test]
    fn a_line_that_is_no_header_ends_a_parts_headers() {
        let raw = "Content-Type: multipart/mixed; boundary=\"b\"\n\n--b\njunk line\nContent-Type: text/html\n\n<p>x</p>\n--b--\n";
        let message = parse(raw);
        let parts = walk(&root_of(&message));

        assert_eq!(content_type(&parts[1]), "text/plain");
        assert_eq!(
            part_text(&parts[1]),
            "junk line\nContent-Type: text/html\n\n<p>x</p>"
        );
    }

    #[test]
    fn many_early_header_ends_are_found_together() {
        let part = "--b\njunk line\nContent-Type: text/html\n\n<p>x</p>\n";
        let raw = format!(
            "Content-Type: multipart/mixed; boundary=\"b\"\n\n{}--b--\n",
            part.repeat(5_000)
        );
        let start = Instant::now();
        let message = parse(&raw);

        assert!(start.elapsed() < Duration::from_secs(2));
        let root = message.root().root_part();
        assert_eq!(root.children().count(), 5_000);
        assert!(
            root.children()
                .all(|part| content_type(&part) == "text/plain")
        );
    }

    #[test]
    fn a_part_inside_a_block_that_ends_early_is_its_text() {
        let raw = "Content-Type: multipart/mixed; boundary=\"a\"\n\n--a\njunk line\n\
                   Content-Type: multipart/mixed; boundary=\"b\"\n\n--b\nmore junk\nX: y\n\nz\n--b--\n--a--\n";
        let message = parse(raw);
        let part = message
            .root()
            .root_part()
            .children()
            .next()
            .expect("a part");

        assert_eq!(
            part_text(&part),
            "junk line\nContent-Type: multipart/mixed; boundary=\"b\"\n\n--b\nmore junk\nX: y\n\nz\n--b--"
        );
    }

    #[test]
    fn eml_files_attached_as_octet_stream_are_found() {
        let raw = "From: F <f@example.com>\nContent-Type: multipart/mixed; boundary=\"b\"\n\n--b\n\
                   Content-Type: application/octet-stream\nContent-Disposition: attachment; filename=\"saved.EML\"\n\
                   Content-Transfer-Encoding: base64\n\nU3ViamVjdDogU3RyaW5nCgpCb2R5\n--b--\n";
        let data = EmailParserClient::new().get_original_eml(raw);

        assert!(!data.forward);
        assert_eq!(data.eml, "Subject: String\n\nBody");
    }
}
