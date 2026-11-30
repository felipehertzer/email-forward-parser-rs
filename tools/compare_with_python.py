"""Compare this crate with the Python package on the same inputs.

Runs the Python package in this interpreter and the crate through `examples/parity.rs` on:

- the fixtures of crisp-oss/email-forward-parser (`--fixtures`, its `test/fixtures` folder),
  each body with its subject and without, and mutations of them;
- random sequences of header labels, separators, mailboxes and whitespace;
- runs of RFC 2047 encoded words in many charsets, through `preprocess_string()`;
- whole messages through `EmailParserClient`: the `.eml` files under `--emls` folders, and the
  fixtures sent as messages of many shapes (charsets, transfer encodings, multiparts, attached).

The Python package must be 0.2.4 or newer: older ones read an 8-bit body in a `str` through
raw-unicode-escape, which the crate never did.

Run it from this repository, with the Python package from PyPI:

    uv run --python 3.15 --with 'email-forward-parser>=0.2.4' python -I tools/compare_with_python.py \\
        --fixtures path/to/email-forward-parser/test/fixtures

It prints each difference and exits 1 when there is one.
"""

import argparse
import base64
import json
import random
import re
import subprocess
import sys
from importlib.metadata import version
from pathlib import Path

from email import policy
from email.message import EmailMessage
from email.mime.application import MIMEApplication
from email.mime.message import MIMEMessage
from email.mime.multipart import MIMEMultipart
from email.mime.text import MIMEText
from email.parser import Parser

from emailforwardparser import forward_parser, utils
from emailforwardparser.client import EmailParserClient

ROOT = Path(__file__).resolve().parent.parent
SURROGATE = re.compile("[\ud800-\udfff]")

LABELS = [
    "From:", "From :", "*From:*", "De:", "De la:", "Von:", "Van:", "Da:", "Od:", "Fra:", "Från:",
    "Kimden:", "Від кого:", "От:", "送信元：", "To:", "À:", "An:", "Para:", "Til:", "Do:", "A:",
    "Komu:", "Кому:", "Cc:", "CC:", "Kopie:", "Dw:", "Копия:", "Subject:", "Objet:", "Betreff:",
    "Asunto:", "Assunto", "Aihe:", "AİHE:", "aıhe:", "Тема:", "Konu:", "Subiectul:", "件名：",
    "Date:", "Datum:", "Data:", "Sent:", "Envoyé:", "Gesendet:", "Enviado:", "Sendt:", "Reply-To:",
    "Répondre à:", "Begin forwarded message:", "> Begin forwarded message:",
    "---------- Forwarded message ---------", "----- Forwarded Message -----",
    "-------- Message transféré --------", "---------- Original Message ----------", "_" * 32,
    'On Mon, 1 Jan 2024, "Jane Doe" <jane@example.com> wrote:',
    "Le lun. 1 janv. 2024, «Jean» <jean@example.fr> a écrit :",
    'Am 01.01.2024 schrieb "Jan" <jan@example.de>:',
    "Jane <jane@example.com> kirjoitti 1.1.2024:", "Fwd:", "FW:", "TR:", "İLT:", "Re:",
]
MAILBOXES = [
    "Jane Doe <jane@example.com>", "<jane@example.com>", "jane@example.com", '"Doe, Jane" <j@x.io>',
    "'Jane' <j@x.io>", "\"'Jane'\" <j@x.io>", "Jane [mailto:jane@example.com]",
    "jane@example.com <mailto:jane@example.com>", "<a@b.co<mailto:a@b.co>>",
    "Jane <a@b.co<mailto:a@b.co>>", "Smith, John", "Undisclosed", "a@b", "user@localhost",
    "=?utf-8?q?J=C3=B6rg?= <jorg@example.com>", "Jane <\nlong.address@example.com>", "Me",
]
FILLERS = [
    " ", "  ", "\n", "\n\n", "\r\n", "\t", "    ", ">", "> ", ">>", ",", ";", ":", "*", "<", ">",
    "[", "]", '"', "'", "\xa0", " ", "\x1c", "﻿", "­", "Hi team", "body text",
    "Mon, 1 Jan 2024 at 12:00 PM", "Original subject", "=20", "mailto:", "İ", "ı",
]
SUBJECTS = [None, "", "Fwd: Original subject", "FW: x", "TR: y", "Re: z", "Plain",
            "=?UTF-8?Q?Fwd:_x?=", "\x00", "Fwd:"]
CHARSETS = [
    "utf-8", "UTF-8", "utf8", "iso-8859-1", "latin1", "us-ascii", "windows-1252", "cp1251",
    "koi8-r", "iso-8859-15", "iso-8859-2", "mac-roman", "cp437", "utf-16", "utf-16le",
    "utf-16-be", "utf-32", "utf-7", "x-unknown", "unknown-8bit", "utf-8*en", "", " utf 8",
    "base64", "cp65001",
]
# Python decodes these and the crate does not (see src/charset.rs), so they are left out.
UNSUPPORTED = ["hz", "iso2022_kr", "johab", "idna", "punycode", "unicode_escape"]
# Decoded with encoding_rs, which only promises CPython's result for valid text.
CJK = {"shift_jis": "日本語のテスト", "gb2312": "中文测试", "big5": "中文測試",
       "euc-kr": "한국어 시험", "iso-2022-jp": "日本語", "gbk": "中文", "euc-jp": "日本語"}


def mutations(rng: random.Random, text: str, count: int) -> list[str]:
    variants = [text.replace("\n", "\r\n"), text.replace("\n", "\r"), text.upper(),
                text.lower(), "\n".join("> " + line for line in text.split("\n")),
                "\n".join("    " + line for line in text.split("\n"))]
    while len(variants) < count:
        chars = list(text)
        for _ in range(rng.randint(1, 4)):
            where = rng.randint(0, len(chars))
            match rng.randint(0, 3):
                case 0:
                    chars[where:where] = list(rng.choice(FILLERS + LABELS + MAILBOXES))
                case 1:
                    del chars[where : where + rng.randint(1, 40)]
                case 2:
                    chars = chars[:where]
                case _:
                    lines = "".join(chars).split("\n")
                    line = rng.randrange(len(lines))
                    lines.insert(rng.randrange(len(lines) + 1), lines[line])
                    chars = list("\n".join(lines))
        variants.append("".join(chars))
    return variants


def token_soup(rng: random.Random) -> str:
    pools = [LABELS, MAILBOXES, FILLERS, FILLERS]
    return "".join(rng.choice(rng.choice(pools)) for _ in range(rng.randint(2, 40)))


# Bytes that steer CPython's ISO-2022-JP decoder: escapes, designations, JIS X 0208 pairs.
ISO_2022_JP_BYTES = b"\x1b\x1b$()B@J&ID\n\x0e!0F|K\\8l~\x7f\x80\xe9"


def encoded_word(rng: random.Random) -> str:
    if rng.random() < 0.1:
        charset = "iso-2022-jp"
        payload = bytes(rng.choice(ISO_2022_JP_BYTES) for _ in range(rng.randint(1, 12)))
        return f"=?{charset}?b?{base64.b64encode(payload).decode()}?="
    if rng.random() < 0.15:
        charset = rng.choice(list(CJK))
        payload = CJK[charset].encode(charset)
    else:
        charset = rng.choice(CHARSETS)
        payload = bytes(rng.randrange(256) for _ in range(rng.randint(0, 8)))
        if rng.random() < 0.5:
            payload = "café €ü".encode("utf-8")
    if rng.random() < 0.5:
        encoding = rng.choice("bB")
        text = base64.b64encode(payload).decode()
        if rng.random() < 0.3:
            text = text.rstrip("=")
        if rng.random() < 0.2:
            text = text[: rng.randint(0, len(text))] + rng.choice(["!", "=", " ", "é", ""])
    else:
        encoding = rng.choice("qQ")
        text = "".join(
            chr(byte) if chr(byte).isalnum() and rng.random() < 0.5 else f"={byte:02X}"
            for byte in payload
        )
        if rng.random() < 0.2:
            text += rng.choice(["_", "=4", "é", "€", " ", "=GG"])
    return f"=?{charset}?{encoding}?{text}?="


def encoded_text(rng: random.Random) -> str:
    gaps = [" ", "\t", "", "  ", " x ", "\n", "\r", " ", "a"]
    return "".join(
        encoded_word(rng) if rng.random() < 0.7 else rng.choice(gaps)
        for _ in range(rng.randint(1, 5))
    )


SENDERS = ["Forwarder <forwarder@example.com>", "Jörg Müller <jorg@example.com>",
           '"Doe, Jane" <jane@example.com>', "plain@example.com"]


def messages(body: str, subject: str | None) -> list[str]:
    """The forwarded body and subject sent as messages of several shapes."""

    def headers(message: EmailMessage | MIMEMultipart, sender: str) -> None:
        message["From"] = sender
        message["To"] = "Parser <parser@example.com>, team@example.com"
        if subject is not None:
            message["Subject"] = subject.strip().replace("\n", " ")

    shapes: list[str] = []
    for index, cte in enumerate([None, "quoted-printable", "base64"]):
        message = EmailMessage()
        headers(message, SENDERS[index % len(SENDERS)])
        message.set_content(body, cte=cte)
        shapes.append(message.as_string())
    for charset in ["iso-8859-1", "windows-1252", "iso-2022-jp", "koi8-r", "shift_jis"]:
        try:
            body.encode(charset)
        except UnicodeEncodeError:
            continue
        message = MIMEText(body, "plain", charset)
        headers(message, SENDERS[1])
        shapes.append(message.as_string())
    alternative = MIMEMultipart("alternative")
    headers(alternative, SENDERS[2])
    alternative.attach(MIMEText(body, "plain", "utf-8"))
    alternative.attach(MIMEText(f"<pre>{body}</pre>", "html", "utf-8"))
    shapes.append(alternative.as_string())
    inner = EmailMessage()
    headers(inner, SENDERS[0])
    inner.set_content(body)
    wrapper = MIMEMultipart()
    wrapper["From"] = SENDERS[3]
    wrapper["Subject"] = "See attached"
    wrapper.attach(MIMEText("Please see the attached email.", "plain", "utf-8"))
    wrapper.attach(MIMEMessage(inner))
    shapes.append(wrapper.as_string())
    saved = MIMEMultipart()
    saved["From"] = SENDERS[0]
    saved.attach(MIMEText("<p>see file</p>", "html", "utf-8"))
    saved.attach(MIMEApplication(inner.as_bytes(), Name="forward.eml"))
    shapes.append(saved.as_string())
    return shapes


HEADER_VALUES = {
    "Subject": ["Fwd: x", "=?utf-8?q?Fwd:_caf=C3=A9?=", "=?ks_c_5601-1987?B?yLi/+LTU?=", "FW: =?iso-8859-1?q?r=E9union?= ok",
                "=?utf-8?b?RndkOiB4?= tail", "TR:", " ", "=?x-unknown?q?Fwd=3A_a?=", "Re: Fwd: y"],
    "From": ["Jane <jane@example.com>", "jane@example.com (Jane)", '"Doe, Jane" <j@x.io>', "<>", "Name only",
             "=?utf-8?q?J=C3=B6rg?= <j@x.io>", "a b@c.io", '"Undisclosed" <>', "a@b@c.io", "x@[1.2.3.4]"],
    "To": ["a@x.io, b@x.io", "team: a@x.io;", "Undisclosed recipients:;", "A <a@x.io>, B", "", "(c) a@x.io"],
    "Date": ["Mon, 1 Jan 2024 12:00:00 +0000", "1 Jan 24 12:00 EST", "garbage", "Mon, 31 Feb 2024 10:00 +0100",
             "Tue, 2 Jan 2024 09:30:00 -0000"],
    "Content-Transfer-Encoding": ["base64", "quoted-printable", "8bit", "7bit", "BASE64", "x-uuencode"],
}


def eml_mutations(rng: random.Random, eml: str, count: int) -> list[str]:
    """The message with its header lines and MIME structure changed."""
    variants = [eml.replace("\n", "\r\n")]
    while len(variants) < count:
        lines = eml.split("\n")
        for _ in range(rng.randint(1, 3)):
            where = rng.randrange(len(lines))
            match rng.randint(0, 5):
                case 0:
                    name = rng.choice(list(HEADER_VALUES))
                    lines.insert(rng.randrange(min(len(lines), 12) + 1),
                                 f"{name}: {rng.choice(HEADER_VALUES[name])}")
                case 1:
                    del lines[where]
                case 2:
                    lines.insert(where, lines[where])
                case 3:
                    lines.insert(where, rng.choice(["", "junk line", " folded", "--", "X-Bad Header: y"]))
                case 4:
                    lines[where] = lines[where].replace("--", "", 1)
                case _:
                    lines[where] = lines[where][: rng.randint(0, len(lines[where]))]
        variants.append("\n".join(lines))
    return variants


def inputs(fixtures: Path | None, rng: random.Random, emls: list[Path]) -> list[dict[str, object]]:
    cases: list[dict[str, object]] = []
    if fixtures is not None:
        for body_file in sorted(fixtures.glob("*_body.txt")):
            body = body_file.read_text(encoding="utf8")
            subject_file = body_file.with_name(body_file.name.replace("_body", "_subject"))
            subject = subject_file.read_text(encoding="utf8") if subject_file.exists() else None
            for variant in [body, *mutations(rng, body, 30)]:
                cases.append({"kind": "forward", "body": variant, "subject": subject})
                cases.append({"kind": "forward", "body": variant, "subject": None})
            for eml in messages(body, subject) + messages(body, None):
                cases.append({"kind": "client", "eml": eml})
                if rng.random() < 0.2:
                    for variant in eml_mutations(rng, eml, 4):
                        cases.append({"kind": "client", "eml": variant})
    for folder in emls:
        for path in sorted(folder.rglob("*.eml")):
            eml = path.read_text(encoding="utf8", errors="replace")
            for variant in [eml, *eml_mutations(rng, eml, 20)]:
                cases.append({"kind": "client", "eml": variant})
    for _ in range(20_000):
        cases.append({"kind": "forward", "body": token_soup(rng), "subject": rng.choice(SUBJECTS)})
    for _ in range(20_000):
        cases.append({"kind": "preprocess", "text": encoded_text(rng)})
    return cases


def clean(value: object) -> object:
    """Lone surrogates, which a Rust string cannot hold, as U+FFFD."""
    if isinstance(value, str):
        return SURROGATE.sub("�", value)
    if isinstance(value, list):
        return [clean(item) for item in value]
    if isinstance(value, dict):
        return {key: clean(item) for key, item in value.items()}
    return value


def eml_summary(eml: str) -> object:
    """What a parser reads back from a rebuilt `.eml`: its headers, body and parts."""
    message = Parser(policy=policy.default).parsestr(eml)
    client = EmailParserClient()
    return clean({
        "headers": {name: client._header(message, name) for name in ["Subject", "From", "To", "Cc"]},
        "body": client._get_body(message).strip(),
        "parts": [part.get_content_type() for part in message.walk() if not part.is_multipart()],
    })


def python_result(case: dict[str, object]) -> object:
    if case["kind"] == "preprocess":
        return clean(utils.preprocess_string(str(case["text"])))
    if case["kind"] == "client":
        client = EmailParserClient()
        try:
            original = client.get_original_eml(str(case["eml"]))
            return {
                "metadata": metadata(client.get_original_metadata(str(case["eml"]))),
                "forward": original["forward"],
                "send_to": clean(original["Send-To"]),
                "eml": eml_summary(original["eml"]),
            }
        except Exception as error:  # noqa: BLE001 - a Python failure is a result to report
            return {"error": type(error).__name__}
    subject = case["subject"]
    return metadata(forward_parser.get_forwarded_metadata(
        str(case["body"]), None if subject is None else str(subject)
    ))


def metadata(result: forward_parser.ForwardMetadata) -> object:
    def mailbox(m: forward_parser.MailboxResult) -> dict[str, str]:
        return {"name": m.name, "address": m.address}

    return clean({
        "forwarded": result.forwarded,
        "message": result.message,
        "email": {
            "date": result.email.date,
            "subject": result.email.subject,
            "body": result.email.body,
            "from": mailbox(result.email.from_),
            "to": [mailbox(m) for m in result.email.to],
            "cc": [mailbox(m) for m in result.email.cc],
        },
    })


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixtures", type=Path, help="crisp-oss/email-forward-parser test/fixtures")
    parser.add_argument("--emls", type=Path, action="append", default=[],
                        help="a folder of .eml files, read as UTF-8 (repeatable)")
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--all", action="store_true", help="print every difference")
    args = parser.parse_args()
    installed = version("email-forward-parser")
    if tuple(int(part) for part in installed.split(".")[:3]) < (0, 2, 4):
        sys.exit(f"email-forward-parser {installed}: the comparison needs 0.2.4 or newer")

    cases = inputs(args.fixtures, random.Random(args.seed), args.emls)
    subprocess.run(["cargo", "build", "--quiet", "--release", "--example", "parity"], cwd=ROOT,
                   check=True)
    rust = subprocess.run(
        [ROOT / "target" / "release" / "examples" / "parity"],
        input="".join(json.dumps(case) + "\n" for case in cases),
        capture_output=True, text=True, check=True, encoding="utf8",
    ).stdout.split("\n")[:-1]  # not splitlines(): U+2028 inside a JSON string is no break

    differences: dict[str, int] = {}
    for case, rust_line in zip(cases, rust, strict=True):
        expected = python_result(case)
        actual = json.loads(rust_line)
        if case["kind"] == "client" and "eml" in actual:
            actual["eml"] = eml_summary(actual["eml"])
        if expected != actual:
            kind = str(case["kind"])
            if kind == "client" and "error" in expected:
                kind = "client-python-raises"
            differences[kind] = differences.get(kind, 0) + 1
            if differences[kind] <= 10 or "--all" in sys.argv:
                print(json.dumps({"input": case, "python": expected, "rust": actual},
                                 ensure_ascii=False))
    print(f"{len(cases)} inputs, differences: {differences or 'none'}", file=sys.stderr)
    sys.exit(1 if differences else 0)


if __name__ == "__main__":
    main()
