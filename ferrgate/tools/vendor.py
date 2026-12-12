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
   (windows-sys, wasm-bindgen, valgrind's crabgrind and its bindgen, ...).
   Those no build of ours compiles are cut to a **stub**: a manifest of its
   name, version, licence and features alone (no dependencies, so no build
   script and no build dependency), and a library of one `compile_error!`
   line, so that a build reaching one fails and names it instead of
   compiling code nobody read. Its checksum file lists the stub's two files.
   "Used" is what `cargo tree` reaches, normal, build and dev edges, for the
   host and for each native target in TARGETS.
3. Applies ferrgate's local patches, tools/patches/<name>-<version>.patch
   (`patch -p1` in that crate's directory), and records each changed file's
   SHA-256 in the crate's .cargo-checksum.json, so cargo takes the patched
   source; a patch that no longer applies fails the run. The list of patches
   and why each exists is DEPENDENCIES.md §5.1.
4. Cargo.lock is resolved again against third_party/ as it now is, offline:
   dependencies removed by patches or stubs drop out of
   the lock, and its directory out of third_party/.
5. Prints the used set, name and version, which the commit message lists.

The build itself never fetches: .cargo/config.toml replaces crates.io by
third_party/ and sets net.offline.
"""

import hashlib
import json
import pathlib
import shutil
import subprocess
import sys
import tomllib

APP = pathlib.Path(__file__).resolve().parent.parent
# `python3 tools/vendor.py fuzz` vendors the fuzz workspace's crates into
# fuzz/third_party/, for the host alone: the fuzz targets' build (with
# libFuzzer's C++) runs on the gate host and never goes into an image.
FUZZ = len(sys.argv) > 1 and sys.argv[1] == "fuzz"
ROOT = APP / "fuzz" if FUZZ else APP
THIRD = ROOT / "third_party"
TARGETS = ("x86_64-unknown-linux-gnu",) if FUZZ else (
    "x86_64-unknown-linux-gnu",
    "x86_64-unknown-none",
    "aarch64-unknown-none-softfloat",
)
STUB_MARK = "ferrgate vendoring stub"
PATCHES = APP / "tools" / "patches"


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


def sha256(path: pathlib.Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def stub(directory: pathlib.Path) -> None:
    manifest = tomllib.loads((directory / "Cargo.toml").read_text())
    package = manifest["package"]
    checksum = json.loads((directory / ".cargo-checksum.json").read_text())
    for entry in directory.iterdir():
        if entry.is_dir():
            shutil.rmtree(entry)
        else:
            entry.unlink()
    # A feature keeps only what names another feature: no `dep:`, no `x/y`.
    features = {
        name: [item for item in items if "/" not in item and not item.startswith("dep:")
               and item in manifest.get("features", {})]
        for name, items in manifest.get("features", {}).items()
    }
    lines = [
        f"# {STUB_MARK}: no ferrgate build compiles {package['name']} (tools/vendor.py)",
        "[package]",
        f"name = {json.dumps(package['name'])}",
        f"version = {json.dumps(package['version'])}",
        f"edition = {json.dumps(package.get('edition', '2021'))}",
        "build = false",
    ]
    if isinstance(package.get("license"), str):
        lines.append(f"license = {json.dumps(package['license'])}")
    lines += ["", "[lib]", 'path = "src/lib.rs"']
    if manifest.get("lib", {}).get("name"):
        lines.append(f"name = {json.dumps(manifest['lib']['name'])}")
    if manifest.get("lib", {}).get("proc-macro"):
        lines.append("proc-macro = true")
    lines += ["", "[features]"]
    lines += [f"{json.dumps(name)} = {json.dumps(items)}" for name, items in features.items()]
    (directory / "Cargo.toml").write_text("\n".join(lines) + "\n")
    (directory / "src").mkdir()
    (directory / "src" / "lib.rs").write_text(
        f'compile_error!("{directory.name} is a {STUB_MARK}: no ferrgate build '
        f'compiles it (ferrgate/tools/vendor.py)");\n'
    )
    files = {name: sha256(directory / name) for name in ("Cargo.toml", "src/lib.rs")}
    (directory / ".cargo-checksum.json").write_text(
        json.dumps({"files": files, "package": checksum.get("package")}) + "\n"
    )


def patch(directory: pathlib.Path, patch_file: pathlib.Path) -> None:
    """Apply one local patch to a vendored crate and re-checksum its files."""
    subprocess.run(
        ["patch", "-p1", "--forward", "--batch", "-d", str(directory), "-i", str(patch_file)],
        check=True, stdout=subprocess.DEVNULL,
    )
    checksum_file = directory / ".cargo-checksum.json"
    checksum = json.loads(checksum_file.read_text())
    for name in checksum["files"]:
        checksum["files"][name] = sha256(directory / name)
    # As cargo vendor writes it: compact, no newline; "package" (the .crate's
    # hash, which Cargo.lock repeats) stays the published one.
    checksum_file.write_text(json.dumps(checksum, separators=(",", ":")))


# Every .cargo/config.toml cargo reads here: the workspace's own and, for
# the fuzz workspace, the app's above it, whose source replacement and
# offline switch would apply to it too.
CONFIGS = [path for path in {ROOT / ".cargo" / "config.toml", APP / ".cargo" / "config.toml"} if path.exists()]


def set_aside() -> None:
    for config in CONFIGS:
        config.rename(config.with_suffix(".toml.vendoring"))


def restore() -> None:
    for config in CONFIGS:
        config.with_suffix(".toml.vendoring").rename(config)


def main() -> int:
    set_aside()
    try:
        return vendor()
    finally:
        restore()


def vendor() -> int:
    run("cargo", "update", "--workspace")
    allowed = (THIRD / "BUILD-SCRIPTS.toml").read_text() if (THIRD / "BUILD-SCRIPTS.toml").exists() else None
    if THIRD.exists():
        shutil.rmtree(THIRD)
    subprocess.run(
        ["cargo", "vendor", "--locked", "--versioned-dirs", str(THIRD)],
        cwd=ROOT, check=True, stdout=subprocess.DEVNULL,
    )
    if allowed is not None:
        # The argued list of build scripts that start a program (Ferrix's
        # docs/APPS.md 3.2) is ours, not cargo vendor's: kept across a run.
        (THIRD / "BUILD-SCRIPTS.toml").write_text(allowed)
    keep = used()
    names = {f"{name}-{version}" for name, version in keep}
    stubbed = []
    for directory in sorted(THIRD.iterdir()):
        if directory.is_dir() and directory.name not in names:
            stub(directory)
            stubbed.append(directory.name)
    # Apply manifest changes before computing the final set of dependencies.
    if PATCHES.exists() and not FUZZ:
        for patch_file in sorted(PATCHES.glob("*.patch")):
            patch(THIRD / patch_file.stem, patch_file)
            print(f"patched: {patch_file.stem}")
    # Resolve again against third_party/ with its stubs, offline, and drop
    # what the lock no longer names.
    restore()
    try:
        run("cargo", "generate-lockfile", "--offline")
        locked = {
            f"{package['name']}-{package['version']}"
            for package in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
            if "source" in package
        }
    finally:
        set_aside()
    for directory in sorted(THIRD.iterdir()):
        if directory.is_dir() and directory.name not in locked:
            shutil.rmtree(directory)
    stubbed = [name for name in stubbed if name in locked]
    print("vendored, used by a build:")
    for name, version in sorted(keep):
        if f"{name}-{version}" not in locked:
            continue
        print(f"  {name} {version}")
    print(f"stubbed (in Cargo.lock, compiled by no build): {len(stubbed)}")
    for name in stubbed:
        print(f"  {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
