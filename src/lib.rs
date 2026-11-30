//! Find the original message in a forwarded email: its sender, recipients, subject, date and
//! body.
//!
//! A Rust port of the Python package
//! [`email-forward-parser`](https://github.com/felipehertzer/email-forward-parser-py), which
//! gives the same results for the same input.
//!
//! [`get_forwarded_metadata`] reads a forwarded body (and optionally its subject);
//! [`EmailParserClient`] reads a whole `.eml` message.
//!
//! ```
//! use email_forward_parser::{MailboxResult, get_forwarded_metadata};
//!
//! let body = "Hi team
//!
//! ---------- Forwarded message ---------
//! From: Jane Doe <jane@example.com>
//! Date: Mon, 1 Jan 2024 at 12:00 PM
//! Subject: Original subject
//! To: Bob <bob@example.com>
//!
//! Original body.
//! ";
//! let result = get_forwarded_metadata(body, Some("Fwd: Original subject"));
//!
//! assert!(result.forwarded);
//! assert_eq!(result.message, "Hi team");
//! assert_eq!(result.email.subject, "Original subject");
//! assert_eq!(result.email.from, MailboxResult::new("Jane Doe", "jane@example.com"));
//! assert_eq!(result.email.to, [MailboxResult::new("Bob", "bob@example.com")]);
//! assert_eq!(result.email.body, "Original body.");
//! ```

mod charset;
pub mod client;
pub mod forward_parser;
mod header;
mod loops;
mod regexs;
mod tables;
pub mod utils;

pub use client::{EmailParserClient, OriginalEml};
pub use forward_parser::{
    ForwardMetadata, MailboxResult, OriginalMetadata, get_forwarded_metadata,
};
