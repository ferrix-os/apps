//! Link the program with the runtime's layout, for the kernel's targets, and
//! build the test site's bundle with the host's bundle builder.

// A build script talks to cargo over stdout; that is the whole interface.
#![allow(
    clippy::print_stdout,
    reason = "stdout is how a build script communicates with cargo"
)]

use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-env-changed=DEP_FERRIX_RT_LINKER_SCRIPT");
    if let Ok(script) = std::env::var("DEP_FERRIX_RT_LINKER_SCRIPT") {
        println!("cargo::rustc-link-arg-bins=-T{script}");
        println!("cargo::rerun-if-changed={script}");
    }
    let site = PathBuf::from("../../tests/site");
    println!("cargo::rerun-if-changed=../../tests/site");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let bundle = out.join("site.fgb");
    if let Err(error) = ferrgate_bundle_tool::run(&site, &bundle) {
        println!("cargo::error=the test site's bundle: {error}");
        return;
    }
    let bytes = std::fs::read(&bundle).unwrap_or_default();
    let digest = ferrgate_bundle_tool::digest(&bytes);
    if let Err(error) = std::fs::write(out.join("site.sha256"), digest) {
        println!("cargo::error=the test site's digest: {error}");
    }
}
