//! Reads JSON lines from stdin and writes what this crate makes of each, for
//! tools/compare_with_python.py to compare with the Python package.
//!
//! Each line is `{"kind": "forward", "body": "...", "subject": "..." | null}`,
//! `{"kind": "preprocess", "text": "..."}`, or `{"kind": "client", "eml": "..."}`.

use std::io::{self, BufRead, Write};

use email_forward_parser::{
    EmailParserClient, ForwardMetadata, MailboxResult, get_forwarded_metadata,
    utils::preprocess_string,
};
use serde_json::{Value, json};

fn mailbox(mailbox: &MailboxResult) -> Value {
    json!({"name": mailbox.name, "address": mailbox.address})
}

fn metadata(result: &ForwardMetadata) -> Value {
    json!({
        "forwarded": result.forwarded,
        "message": result.message,
        "email": {
            "date": result.email.date,
            "subject": result.email.subject,
            "body": result.email.body,
            "from": mailbox(&result.email.from),
            "to": result.email.to.iter().map(mailbox).collect::<Vec<_>>(),
            "cc": result.email.cc.iter().map(mailbox).collect::<Vec<_>>(),
        },
    })
}

fn main() -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let input: Value = serde_json::from_str(&line?).expect("a JSON line");
        let text = |key: &str| input[key].as_str().map(str::to_owned);
        let output = match input["kind"].as_str() {
            Some("forward") => {
                let body = text("body").expect("a body");
                metadata(&get_forwarded_metadata(&body, text("subject").as_deref()))
            }
            Some("client") => {
                let eml = text("eml").expect("an eml");
                let client = EmailParserClient::new();
                let original = client.get_original_eml(&eml);
                json!({
                    "metadata": metadata(&client.get_original_metadata(&eml)),
                    "forward": original.forward,
                    "send_to": original.send_to,
                    "eml": original.eml,
                })
            }
            Some("preprocess") => json!(preprocess_string(&text("text").expect("a text"))),
            kind => panic!("unknown kind {kind:?}"),
        };
        serde_json::to_writer(&mut out, &output)?;
        out.write_all(b"\n")?;
    }
    out.flush()
}
