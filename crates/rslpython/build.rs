//! Linker settings.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|system| system == "macos") {
        // A dependency of the Postgres client names two system frameworks that nothing here
        // uses. Loading them would add about a millisecond to every start.
        println!("cargo::rustc-link-arg-bins=-Wl,-dead_strip_dylibs");
    }
}
