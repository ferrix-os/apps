#!/usr/bin/env python3
"""Vendor ferrgate's outside crates into third_party/ (docs/DEPENDENCIES.md §5).

Run from ferrgate/ on a host with network access, after a manifest changes:

    python3 tools/vendor.py

It sets .cargo/config.toml aside while it runs (that file points cargo at
third_party/ and forbids the network), updates Cargo.lock for the manifests
as they are (`cargo update --workspace`, which moves no locked version), and
puts the file back.

1. `cargo vendor --locked` copies every package Cargo.lock names into
   third_party/<name>-<version>/, each with cargo's .cargo-checksum.json, so a
   file changed by hand fails the build.
2. Cargo.lock names every package any feature or platform could reach
   (windows-sys, wasm-bindgen, ring, bindgen ...). Those no build of ours
   compiles are cut to a **stub**: their Cargo.toml kept, so that cargo can
   still resolve the lock offline, and their library replaced by one
   `compile_error!` line, so that a build reaching one fails and names it
   instead of compiling code nobody read. A stub's checksum file lists no
   files and keeps the package checksum Cargo.lock holds.
   "Used" is what `cargo tree` reaches, normal, build and dev edges, for the
   host and for each native target in TARGETS.
3. Prints the used set, name and version, which the commit message lists.

The build itself never fetches: .cargo/config.toml replaces crates.io by
third_party/ and sets net.offline.
"""

import json
import pathlib
import shutil
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
THIRD = ROOT / "third_party"
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "x86_64-unknown-none",
    "aarch64-unknown-none-softfloat",
)
STUB_MARK = "ferrgate vendoring stub"


def run(*args: str) -> str:
    done = subprocess.run(args, cwd=ROOT, check=True, capture_output=True, text=True)
    return done.stdout


def used() -> set[tuple[str, str]]:
    found = set()
    for target in TARGETS:
        out = run(
            "cargo", "tree", "--locked", "--workspace", "--target", target,
            "-e", "normal,build,dev", "--prefix", "none", "--no-dedupe",
        )
        for line in out.splitlines():
            parts = line.split()
            if len(parts) < 2 or not parts[1].startswith("v") or "(/" in line:
                continue  # blank, or one of our own workspace members
            found.add((parts[0], parts[1][1:]))
    return found


def stub(directory: pathlib.Path) -> None:
    manifest = tomllib.loads((directory / "Cargo.toml").read_text())
    lib = manifest.get("lib", {}).get("path", "src/lib.rs")
    checksum = json.loads((directory / ".cargo-checksum.json").read_text())
    keep = {"Cargo.toml"}
    for entry in directory.iterdir():
        if entry.name in keep or entry.name == ".cargo-checksum.json":
            continue
        if entry.is_dir():
            shutil.rmtree(entry)
        else:
            entry.unlink()
    target = directory / lib
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(
        f'compile_error!("{directory.name} is a {STUB_MARK}: no ferrgate build '
        f'compiles it (ferrgate/tools/vendor.py)");\n'
    )
    (directory / ".cargo-checksum.json").write_text(
        json.dumps({"files": {}, "package": checksum.get("package")}) + "\n"
    )


CONFIG = ROOT / ".cargo" / "config.toml"
ASIDE = ROOT / ".cargo" / "config.toml.vendoring"


def main() -> int:
    CONFIG.rename(ASIDE)
    try:
        return vendor()
    finally:
        ASIDE.rename(CONFIG)


def vendor() -> int:
    run("cargo", "update", "--workspace")
    if THIRD.exists():
        shutil.rmtree(THIRD)
    subprocess.run(
        ["cargo", "vendor", "--locked", "--versioned-dirs", str(THIRD)],
        cwd=ROOT, check=True, stdout=subprocess.DEVNULL,
    )
    keep = used()
    names = {f"{name}-{version}" for name, version in keep}
    stubbed = []
    for directory in sorted(THIRD.iterdir()):
        if directory.name not in names:
            stub(directory)
            stubbed.append(directory.name)
    print("vendored, used by a build:")
    for name, version in sorted(keep):
        print(f"  {name} {version}")
    print(f"stubbed (in Cargo.lock, compiled by no build): {len(stubbed)}")
    for name in stubbed:
        print(f"  {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
