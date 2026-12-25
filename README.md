# email-forward-parser-rs

[![crates.io](https://img.shields.io/crates/v/email-forward-parser.svg)](https://crates.io/crates/email-forward-parser)
[![docs.rs](https://img.shields.io/docsrs/email-forward-parser)](https://docs.rs/email-forward-parser)

`email-forward-parser` finds the original message in a forwarded email: its sender,
recipients, subject, date and body. It reads plain forwarded bodies or whole `.eml`
messages, including common MIME encodings and attached `.eml` files.

It is a Rust port of the Python package
[`email-forward-parser`](https://github.com/felipehertzer/email-forward-parser-py) and
gives the same results for the same input (see [Parity with Python](#parity-with-python)).

## Features

- Detects forwarded messages from subject prefixes such as `Fwd:` and `FW:`.
- Parses forwarded bodies from Gmail, Apple Mail, Outlook/Office 365, Thunderbird,
  Yahoo Mail, HubSpot, Missive, IONOS, and several localized clients.
- Extracts the original `From`, `To`, `Cc`, `Subject`, `Date` and body.
- Reads a forwarded thread as the message that was forwarded: the headers are its own, and
  the messages it quotes stay in its body.
- Reads whole `.eml` messages: quoted-printable and base64 text, RFC 2047 encoded
  words, the charsets CPython knows, and attached `message/rfc822` or `.eml` parts.
- Rebuilds an `.eml` of the original message when a forwarded one is found.
- Linear-time regexes (the `regex` crate): no pattern backtracks on long input.

## Installation

```bash
cargo add email-forward-parser
```

The crate is `email-forward-parser`; in code it is `email_forward_parser`. It uses
edition 2024 and is built and tested on stable Rust 1.100.

## Quick start

Use `get_forwarded_metadata()` when you already have the email body text.

```rust
use email_forward_parser::{MailboxResult, get_forwarded_metadata};

let body = "Hi team

---------- Forwarded message ---------
From: Jane Doe <jane@example.com>
Date: Mon, 1 Jan 2024 at 12:00 PM
Subject: Original subject
To: Bob <bob@example.com>
Cc: Copy <copy@example.com>

Original body.
";

let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));

assert!(result.forwarded);
assert_eq!(result.message, "Hi team");
assert_eq!(result.email.subject, "Original subject");
assert_eq!(result.email.from, MailboxResult::new("Jane Doe", "jane@example.com"));
assert_eq!(result.email.to[0].address, "bob@example.com");
assert_eq!(result.email.cc[0].address, "copy@example.com");
assert_eq!(result.email.body, "Original body.");
```

Use `EmailParserClient` when you have a whole `.eml` message.

```rust
use email_forward_parser::EmailParserClient;

let client = EmailParserClient::new();
let metadata = client.get_original_metadata_from_file("forwarded.eml")?;

if metadata.forwarded {
    println!("{}", metadata.email.from.address);
    println!("{}", metadata.email.subject);
    println!("{}", metadata.email.body);
}
```

## API

### `get_forwarded_metadata(body: &str, subject: Option<&str>) -> ForwardMetadata`

Parses a forwarded body. The subject is optional: passing it finds forwards that have
a forwarded subject prefix but no separator line in the body. A subject that is only the
prefix (`Fwd:`) counts too, and the quoted subject is used.

### `ForwardMetadata`

```rust
pub struct ForwardMetadata {
    pub forwarded: bool,          // forwarded content was found
    pub message: String,          // the forwarder's note, before the forwarded block
    pub email: OriginalMetadata,  // the original message
}
```

### `OriginalMetadata`

```rust
pub struct OriginalMetadata {
    pub date: String,
    pub subject: String,
    pub body: String,
    pub from: MailboxResult,
    pub to: Vec<MailboxResult>,
    pub cc: Vec<MailboxResult>,
}
```

### `MailboxResult`

```rust
pub struct MailboxResult {
    pub name: String,
    pub address: String,
}
```

When a mailbox has no valid email address, `address` is empty and the raw value is
kept in `name`.

### `EmailParserClient`

- `get_original_metadata(&self, email: &str) -> ForwardMetadata`: the forwarded
  message when the body holds one; else the attached message's metadata, or the
  forwarded message inside it; else the message's own headers and body, with
  `forwarded` false.
- `get_original_metadata_from_file(&self, path) -> io::Result<ForwardMetadata>`: the
  same, for a UTF-8 file.
- `get_original_eml(&self, email: &str) -> OriginalEml`: the original message as
  `.eml` text. An attached message is returned as it is; a forwarded message is
  rebuilt from its body, with the HTML parts and attachments; anything else is
  returned as it is.
- `get_original_eml_from_file(&self, path) -> io::Result<OriginalEml>`: the same, for
  a UTF-8 file.

```rust
pub struct OriginalEml {
    pub forward: bool,    // a forwarded message was found
    pub eml: String,      // the original message as .eml text
    pub send_to: String,  // the first address of the message's From header
}
```

`email_forward_parser::forward_parser` and `email_forward_parser::utils` also expose
the Python package's lower-level functions (`parse_subject`, `parse_body`,
`parse_original_email`, `preprocess_string`, ...) under the same names.

## Parity with Python

The port gives the Python package's results, and follows CPython where the package leans
on it: `\s` and `str.strip()` whitespace, case folding, `splitlines()`,
`email.header.decode_header`, base64 and quoted-printable decoding, codec names and
aliases, and the single-byte, UTF-7, ISO-2022-JP and JIS tables. The tables in
`src/tables.rs` are generated from CPython 3.15 by `tools/generate_tables.py`.

`tools/compare_with_python.py` runs both on the same inputs: the
[crisp-oss/email-forward-parser](https://github.com/crisp-oss/email-forward-parser)
fixtures, mutations of them, random header soup, encoded words in many charsets, and
`.eml` messages of many shapes. Against `email-forward-parser` 0.3.0:

- The parser gives the same result on every input (a run's 29,720 bodies and encoded words),
  except malformed EUC-JP, Shift_JIS and Big5 bytes: `encoding_rs` resyncs after a bad byte
  where CPython's codecs don't.
- The client differs on about 0.5% of messages (21 of the run's 4,371), all malformed:
  text after an address in an address header, truncated addresses, duplicate
  `Content-Type` headers and broken boundaries. `mail-parser` and Python's `email`
  package read those differently.

Python 0.2.3 and older read an 8-bit body in a `str` through raw-unicode-escape
("café" became "caf�"), wrote an empty `Date:` for dates that aren't RFC 5322
and raised on non-ASCII addresses. The crate never did, and 0.2.4 fixed all three.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The pre-push hook in `.githooks` runs the same checks on the commits being pushed.
Turn it on once per clone:

```bash
git config core.hooksPath .githooks
```

Compare with the Python package (needs [uv](https://docs.astral.sh/uv/) and a clone of
crisp-oss/email-forward-parser for its fixtures):

```bash
uv run --python 3.15 --with 'email-forward-parser>=0.3.0' python -I tools/compare_with_python.py --fixtures ../email-forward-parser/test/fixtures
```

Write the tables again after a CPython update (`--check` only compares):

```bash
uv run --python 3.15 python -I tools/generate_tables.py
```

## License and credits

This project is distributed under the Apache License, Version 2.0. See
[`LICENSE`](LICENSE) for the full license text and [`NOTICE`](NOTICE) for the
attribution notices.

The Python package was originally created by Garrett Marking, with maintenance and
fixes by Felipe Hertzer. This Rust port is by Felipe Hertzer.
