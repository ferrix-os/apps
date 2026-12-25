"""A folder of pages as the bundle the site is served from; overlay.py and
publish.py make theirs with it."""

import gzip
import pathlib
import re
import shutil
import subprocess
import tempfile

APP = pathlib.Path(__file__).resolve().parent.parent.parent
TEXT = (".html", ".css", ".js", ".svg", ".json", ".txt")
BROTLI = "process.stdout.write(require('zlib').brotliCompressSync(require('fs').readFileSync(0)))"


def bundle(site, out):
    """Write `site`'s bundle to `out`, and give its digest. Beside each text
    file go its compressed twins, where they are smaller: fg-files sends the one
    the browser takes. Brotli comes from node, if it is there."""
    with tempfile.TemporaryDirectory() as made:
        pages = pathlib.Path(made) / "site"
        shutil.copytree(site, pages)
        for page in sorted(pages.rglob("*")):
            if page.suffix not in TEXT:
                continue
            plain = page.read_bytes()
            twins = {".gz": gzip.compress(plain, 9, mtime=0)}
            if shutil.which("node"):
                twins[".br"] = subprocess.run(
                    ["node", "-e", BROTLI], input=plain, check=True, capture_output=True
                ).stdout
            for suffix, twin in twins.items():
                if len(twin) < len(plain):
                    page.with_name(page.name + suffix).write_bytes(twin)
        said = subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "-p", "ferrgate-bundle-tool", "--features", "host",
             "--", str(pages), str(pathlib.Path(out).resolve())],
            cwd=APP, check=True, capture_output=True, text=True,
        ).stdout
    return re.search(r"\b[0-9a-f]{64}\b", said)[0]
