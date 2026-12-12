#!/usr/bin/env python3
"""Generate ferrgate-hpack's tables from the text of RFC 7541.

    curl -s https://www.rfc-editor.org/rfc/rfc7541.txt -o rfc7541.txt
    python3 -I tools/hpack_tables.py rfc7541.txt lib/hpack/src
    cargo fmt -p ferrgate-hpack

Writes two files, each saying where it came from:

* tables.rs: the static table (Appendix A, 61 entries) and the Huffman code
  (Appendix B, 257 symbols). Each code is read twice, from its bits and from
  its hex, and the two must agree with each other and with its length.
* examples.rs: the examples of Appendix C.2 to C.6, for the tests: each
  header list, its encoding, and the dynamic table after it. A table entry
  wrapped over two lines is joined with a space and checked against the size
  the RFC prints for it.

Nothing here is typed from memory: a table that does not parse as the RFC
lays it out stops the script.
"""

import re
import sys
from pathlib import Path

PAGE_BREAK = re.compile(r"^(Peon & Ruellan .*\[Page \d+\]|RFC 7541 +HPACK +May 2015)$")


def lines_of(text):
    """The RFC's lines without page headers, footers and form feeds."""
    out = []
    for line in text.split("\n"):
        line = line.replace("\f", "").rstrip()
        if PAGE_BREAK.match(line.strip()):
            continue
        out.append(line)
    return out


def between(lines, start, end):
    """The lines after the one equal to `start` (stripped) up to `end`."""
    first = next(i for i, line in enumerate(lines) if line.strip() == start)
    last = next(i for i, line in enumerate(lines) if i > first and line.strip() == end)
    return lines[first + 1 : last]


def static_table(lines):
    body = between(lines, "Appendix A.  Static Table Definition", "Appendix B.  Huffman Code")
    row = re.compile(r"^\s*\| (\d+)\s*\| (\S+)\s*\|(.*)\|$")
    entries = []
    for line in body:
        match = row.match(line)
        if not match:
            continue
        index, name, value = int(match[1]), match[2], match[3].strip()
        if index != len(entries) + 1:
            sys.exit(f"static table: index {index} out of order")
        entries.append((name.encode(), value.encode()))
    if len(entries) != 61:
        sys.exit(f"static table: {len(entries)} entries, not 61")
    return entries


def huffman_code(lines):
    body = between(lines, "Appendix B.  Huffman Code", "Appendix C.  Examples")
    row = re.compile(r"^\s*(?:'.'|EOS)?\s*\(\s*(\d+)\)\s+\|([01|]+)\s+([0-9a-f]+)\s+\[\s*(\d+)\]$")
    codes = []
    for line in body:
        match = row.match(line)
        if not match:
            continue
        symbol, bits, hexcode, length = int(match[1]), match[2].replace("|", ""), int(match[3], 16), int(match[4])
        if symbol != len(codes):
            sys.exit(f"huffman: symbol {symbol} out of order")
        if len(bits) != length or int(bits, 2) != hexcode:
            sys.exit(f"huffman: symbol {symbol}: bits, hex and length disagree")
        codes.append((hexcode, length))
    if len(codes) != 257:
        sys.exit(f"huffman: {len(codes)} symbols, not 257")
    # A prefix code: no code is a prefix of another, and Kraft's sum is one.
    kraft = sum(2 ** (30 - length) for _, length in codes)
    if kraft != 2**30:
        sys.exit("huffman: the code is not complete")
    return codes


def rust_bytes(data):
    out = []
    for byte in data:
        char = chr(byte)
        if char in "\"\\":
            out.append("\\" + char)
        elif 0x20 <= byte < 0x7F:
            out.append(char)
        else:
            out.append(f"\\x{byte:02x}")
    return 'b"' + "".join(out) + '"'


def split_field(text):
    # A pseudo-header's name starts with its own colon.
    cut = text.index(": ", 1)
    return text[:cut].encode(), text[cut + 2 :].encode()


def example(lines):
    """One example's header list, encoding and table after it."""
    stripped = [line.strip() for line in lines]
    start = stripped.index("Header list to encode:")
    hexdump = stripped.index("Hex dump of encoded data:")
    decoding = stripped.index("Decoding process:")
    fields = [split_field(line) for line in stripped[start + 1 : hexdump] if line]
    encoded = bytes.fromhex("".join(line.split("|")[0].replace(" ", "") for line in stripped[hexdump + 1 : decoding]))
    table, size = [], 0
    rest = stripped[decoding:]
    after = next(i for i, line in enumerate(rest) if line.lower().startswith("dynamic table (after decoding):"))
    if rest[after].lower().endswith("empty."):
        return fields, encoded, table, size
    entry = re.compile(r"^\[\s*(\d+)\] \(s =\s*(\d+)\) (.*)$")
    for line in rest[after + 1 :]:
        match = entry.match(line)
        if match:
            table.append([int(match[2]), match[3]])
        elif line.startswith("Table size:"):
            size = int(line.split(":")[1])
            break
        elif line and table:
            table[-1][1] += " " + line
    checked = []
    for entry_size, text in table:
        name, value = split_field(text)
        if len(name) + len(value) + 32 != entry_size:
            sys.exit(f"example table entry {text!r}: size {entry_size} does not add up")
        checked.append((name, value, entry_size))
    if sum(s for _, _, s in checked) != size:
        sys.exit("example table: sizes do not add up to the table size")
    return fields, encoded, checked, size


def examples(lines):
    heading = re.compile(r"^C\.(\d)\.(\d)\.  (.*)$")
    marks = [(i, heading.match(line)) for i, line in enumerate(lines) if heading.match(line)]
    end = next(i for i, line in enumerate(lines) if line.startswith("Acknowledgments") or line.startswith("Authors' Addresses"))
    out = {}
    for n, (i, match) in enumerate(marks):
        group = int(match[1])
        if group < 2:
            continue
        stop = marks[n + 1][0] if n + 1 < len(marks) else end
        out.setdefault(group, []).append((f"C.{match[1]}.{match[2]}", example(lines[i:stop])))
    expected = {2: 4, 3: 3, 4: 3, 5: 3, 6: 3}
    if {group: len(items) for group, items in out.items()} != expected:
        sys.exit("examples: not the sections of Appendix C")
    return out


HEADER = """// @generated by tools/hpack_tables.py from the text of RFC 7541
// (https://www.rfc-editor.org/rfc/rfc7541.txt), {what}.
// Regenerate rather than edit.
"""


def write_tables(path, static, codes):
    out = [HEADER.format(what="Appendix A and Appendix B")]
    out.append("//! The static table (RFC 7541 Appendix A) and the Huffman code (Appendix B).")
    out.append("")
    out.append("/// The static table: index `i` (1 to 61) is `STATIC[i - 1]`, a name and a value.")
    out.append(f"pub(crate) const STATIC: [(&[u8], &[u8]); {len(static)}] = [")
    for name, value in static:
        out.append(f"    ({rust_bytes(name)}, {rust_bytes(value)}),")
    out.append("];")
    out.append("")
    out.append("/// The Huffman code: symbol `s` (0 to 255, and 256 for EOS) is `HUFFMAN[s]`,")
    out.append("/// its code aligned to the least significant bit and its length in bits.")
    out.append(f"pub(crate) const HUFFMAN: [(u32, u8); {len(codes)}] = [")
    for symbol, (code, length) in enumerate(codes):
        out.append(f"    (0x{code:x}, {length}), // {symbol}")
    out.append("];")
    path.write_text("\n".join(out) + "\n")


def write_examples(path, groups):
    out = [HEADER.format(what="Appendix C.2 to C.6")]
    out.append("//! The examples of RFC 7541 Appendix C.2 to C.6, for the tests.")
    out.append("")
    out.append("/// One example: a header list, its encoding, and the dynamic table after")
    out.append("/// it is decoded (newest first, each entry's name, value and size).")
    out.append("pub(crate) struct Example {")
    out.append("    pub section: &'static str,")
    out.append("    pub fields: &'static [(&'static [u8], &'static [u8])],")
    out.append("    pub encoded: &'static [u8],")
    out.append("    pub table: &'static [(&'static [u8], &'static [u8], usize)],")
    out.append("    pub table_size: usize,")
    out.append("}")
    names = {2: "C2", 3: "C3", 4: "C4", 5: "C5", 6: "C6"}
    for group, items in sorted(groups.items()):
        out.append("")
        out.append(f"pub(crate) const {names[group]}: [Example; {len(items)}] = [")
        for section, (fields, encoded, table, size) in items:
            out.append("    Example {")
            out.append(f'        section: "{section}",')
            out.append("        fields: &[")
            for name, value in fields:
                out.append(f"            ({rust_bytes(name)}, {rust_bytes(value)}),")
            out.append("        ],")
            out.append("        encoded: &[")
            for chunk in range(0, len(encoded), 12):
                part = encoded[chunk : chunk + 12]
                out.append("            " + " ".join(f"0x{byte:02x}," for byte in part))
            out.append("        ],")
            out.append("        table: &[")
            for name, value, entry_size in table:
                out.append(f"            ({rust_bytes(name)}, {rust_bytes(value)}, {entry_size}),")
            out.append("        ],")
            out.append(f"        table_size: {size},")
            out.append("    },")
        out.append("];")
    path.write_text("\n".join(out) + "\n")


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: hpack_tables.py rfc7541.txt OUT_DIR")
    lines = lines_of(Path(sys.argv[1]).read_text())
    out = Path(sys.argv[2])
    write_tables(out / "tables.rs", static_table(lines), huffman_code(lines))
    write_examples(out / "examples.rs", examples(lines))


if __name__ == "__main__":
    main()
