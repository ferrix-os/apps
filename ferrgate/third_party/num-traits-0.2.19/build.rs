fn main() {
    // All supported Ferrix targets have f64::total_cmp (stable since Rust 1.62).
    println!("cargo:rustc-check-cfg=cfg(has_total_cmp)");
    println!("cargo:rustc-cfg=has_total_cmp");
    println!("cargo:rerun-if-changed=build.rs");
}
