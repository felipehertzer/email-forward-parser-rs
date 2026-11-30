"""Write src/tables.rs from the CPython that runs this script.

The Python package leans on CPython for three things this crate has to do the same way:
which characters `unicodedata` calls non-graphic, how `codecs.lookup()` resolves a charset
label, and what each single-byte codec decodes a byte to. This script copies them out.

Run it with the newest CPython the Python package supports:

    uv run --python 3.15 python -I tools/generate_tables.py

`--check` exits 1 when src/tables.rs differs from what it would write.
"""

import encodings
import encodings.aliases
import importlib
import pkgutil
import platform
import sys
import unicodedata
from pathlib import Path

TABLES = Path(__file__).resolve().parent.parent / "src" / "tables.rs"

# Codecs CPython decodes natively. The single-byte ones are read from their tables below.
NATIVE = {
    "ascii": "Codec::Ascii",
    "charmap": "Codec::Latin1",  # charmap_decode() without a table maps each byte to its code point
    "latin_1": "Codec::Latin1",
    "utf_7": "Codec::Utf7",
    "utf_8": "Codec::Utf8",
    "utf_8_sig": "Codec::Utf8Sig",
    "utf_16": "Codec::Utf16",
    "utf_16_be": "Codec::Utf16Be",
    "utf_16_le": "Codec::Utf16Le",
    "utf_32": "Codec::Utf32",
    "utf_32_be": "Codec::Utf32Be",
    "utf_32_le": "Codec::Utf32Le",
}

# CPython's ISO-2022-JP codecs, decoded with CPython's ISO-2022-JP decoder ported to Rust. The
# extended ones designate more charsets, which that decoder reads as errors.
ISO_2022_JP = {"iso2022_jp", "iso2022_jp_1", "iso2022_jp_2", "iso2022_jp_2004", "iso2022_jp_3",
               "iso2022_jp_ext"}

# CPython's other CJK codecs, decoded with the WHATWG encoding encoding_rs has for the family.
MULTI_BYTE = {
    "big5": "BIG5",
    "big5hkscs": "BIG5",
    "cp932": "SHIFT_JIS",
    "cp949": "EUC_KR",
    "cp950": "BIG5",
    "euc_jis_2004": "EUC_JP",
    "euc_jisx0213": "EUC_JP",
    "euc_jp": "EUC_JP",
    "euc_kr": "EUC_KR",
    "gb18030": "GB18030",
    "gb2312": "GBK",
    "gbk": "GBK",
    "shift_jis": "SHIFT_JIS",
    "shift_jis_2004": "SHIFT_JIS",
    "shift_jisx0213": "SHIFT_JIS",
}


def non_graphic_ranges() -> list[tuple[int, int]]:
    """Inclusive ranges of what utils.is_graphic() rejects: category C*, except \\t \\n \\r.

    Surrogates are left out: a Rust string cannot hold one.
    """
    ranges: list[tuple[int, int]] = []
    for code in range(sys.maxunicode + 1):
        if 0xD800 <= code <= 0xDFFF or chr(code) in "\t\n\r":
            continue
        if unicodedata.category(chr(code))[0] != "C":
            continue
        if ranges and ranges[-1][1] == code - 1:
            ranges[-1] = (ranges[-1][0], code)
        elif ranges and ranges[-1][1] == 0xD7FF and code == 0xE000:
            ranges[-1] = (ranges[-1][0], code)  # across the surrogates
        else:
            ranges.append((code, code))
    return ranges


def codec_modules() -> dict[str, str]:
    """Every module of `encodings` that imports, as `search_function()` would find it."""
    modules: dict[str, str] = {}
    for info in pkgutil.iter_modules(encodings.__path__):
        try:
            module = importlib.import_module(f"encodings.{info.name}")
        except ImportError:
            continue  # mbcs, oem: Windows only
        getregentry = getattr(module, "getregentry", None)
        if getregentry is None:
            modules[info.name] = "None"  # imports, but is no codec (aliases)
            continue
        if not getregentry()._is_text_encoding:
            modules[info.name] = "None"  # base64, rot13, zlib: bytes.decode() refuses them
            continue
        if info.name in NATIVE:
            modules[info.name] = f"Some({NATIVE[info.name]})"
        elif info.name in ISO_2022_JP:
            modules[info.name] = "Some(Codec::Iso2022Jp)"
        elif info.name in MULTI_BYTE:
            modules[info.name] = f"Some(Codec::MultiByte(&encoding_rs::{MULTI_BYTE[info.name]}_INIT))"
        elif isinstance(getattr(module, "decoding_table", None), str):
            modules[info.name] = f"Some(Codec::SingleByte(&{info.name.upper()}))"
        else:
            # hz, iso2022_kr, johab, idna, punycode, the escape codecs, undefined: Python
            # decodes them and this crate does not, so they read as an unknown charset.
            modules[info.name] = "Some(Codec::Unsupported)"
    return modules


def single_byte_table(name: str) -> list[int]:
    table = [ord(bytes([byte]).decode(name, "replace")) for byte in range(256)]
    if bytes(range(256)).decode(name, "replace") != "".join(map(chr, table)):
        raise SystemExit(f"{name} is not a single-byte codec")
    if max(table) > 0xFFFF:
        raise SystemExit(f"{name} decodes past the BMP")
    return table


def jis_x_0208_table() -> list[int]:
    """The character of each JIS X 0208 row and cell (0x21..0x7E each), 0 where there is none."""
    table = []
    for row in range(0x21, 0x7F):
        for cell in range(0x21, 0x7F):
            try:
                table.append(ord(bytes([0x1B, 0x24, 0x42, row, cell]).decode("iso2022_jp")))
            except UnicodeDecodeError:
                table.append(0)
    return table


def rust_str(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def render() -> str:
    modules = codec_modules()
    single_byte = sorted(name for name, codec in modules.items() if "SingleByte" in codec)
    aliases = sorted(encodings.aliases.aliases.items())
    lines = [
        f"//! Generated by tools/generate_tables.py from CPython {platform.python_version()}"
        f" (Unicode {unicodedata.unidata_version}): do not edit by hand.",
        "",
        "use crate::charset::Codec;",
        "",
        "/// Inclusive ranges of the characters `is_graphic` rejects: general category C*,",
        "/// except tab, line feed and carriage return.",
        "#[rustfmt::skip]",
        "pub(crate) static NON_GRAPHIC: &[(char, char)] = &[",
    ]
    lines += [
        f"    ('\\u{{{start:x}}}', '\\u{{{end:x}}}')," for start, end in non_graphic_ranges()
    ]
    lines += [
        "];",
        "",
        "/// `encodings.aliases.aliases`: a normalized charset label and the codec module it names.",
        "#[rustfmt::skip]",
        "pub(crate) static CODEC_ALIASES: &[(&str, &str)] = &[",
    ]
    lines += [f"    ({rust_str(alias)}, {rust_str(module)})," for alias, module in aliases]
    lines += [
        "];",
        "",
        "/// The modules of `encodings` that import, and the codec each decodes with: `None` for a",
        "/// module that is not a text codec.",
        "#[rustfmt::skip]",
        "pub(crate) static CODEC_MODULES: &[(&str, Option<Codec>)] = &[",
    ]
    lines += [f"    ({rust_str(name)}, {codec})," for name, codec in sorted(modules.items())]
    lines.append("];")
    jis = jis_x_0208_table()
    lines += [
        "",
        "/// JIS X 0208 as CPython's `iso2022_jp` decodes it: the character of row `r` and cell `c`",
        "/// (0x21..=0x7E each) at `(r - 0x21) * 94 + (c - 0x21)`, 0 where there is none.",
        "#[rustfmt::skip]",
        "pub(crate) static JIS_X_0208: [u16; 94 * 94] = [",
    ]
    for row in range(0, len(jis), 8):
        lines.append("    " + " ".join(f"0x{code:04X}," for code in jis[row : row + 8]))
    lines.append("];")
    for name in single_byte:
        table = single_byte_table(name)
        lines += ["", "#[rustfmt::skip]", f"static {name.upper()}: [u16; 256] = ["]
        for row in range(0, 256, 8):
            lines.append("    " + " ".join(f"0x{code:04X}," for code in table[row : row + 8]))
        lines.append("];")
    return "\n".join(lines) + "\n"


def main() -> None:
    content = render()
    if sys.argv[1:] == ["--check"]:
        if TABLES.read_text(encoding="utf8") != content:
            raise SystemExit("src/tables.rs is out of date: run tools/generate_tables.py")
        return
    TABLES.write_text(content, encoding="utf8")


if __name__ == "__main__":
    main()
