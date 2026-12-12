#!/usr/bin/env python3
"""Regenerate the QPACK static table from https://www.rfc-editor.org/rfc/rfc9204.txt.

    python3 -I tools/qpack_table.py rfc9204.txt > lib/qpack/src/table.rs
    cargo fmt -p ferrgate-qpack
"""

import json
import sys
from pathlib import Path


def entries(text):
    body = text.split("\nAppendix A.  Static Table\n", 1)[1].split("Table 4: Static Table", 1)[0]
    rows = []
    for line in body.splitlines():
        if not line.startswith("   |"):
            continue
        _, index, name, value, _ = [s.strip() for s in line.split("|")]
        if index == "Index":
            continue
        if index:
            if int(index) != len(rows) or not name:
                sys.exit("invalid static table index or name")
            rows.append((name, value))
        else:
            # Wrapped tokens break at '/' and '-'. Semicolons separate words.
            last_name, last_value = rows.pop()
            if name or not last_value.endswith(("/", "-", ";")):
                sys.exit("unrecognized table wrap")
            rows.append((last_name, last_value + (" " if last_value.endswith(";") else "") + value))
    if len(rows) != 99:
        sys.exit("incomplete static table")
    return rows


if __name__ == "__main__":
    table = entries(Path(sys.argv[1]).read_text(encoding="utf-8"))
    print("// Generated from RFC 9204 Appendix A by tools/qpack_table.py.")
    print("pub(crate) const TABLE: [(&[u8], &[u8]); 99] = [")
    for name, value in table:
        print(f"    (b{json.dumps(name)}, b{json.dumps(value)}),")
    print("];")
