//! Put the functions that a container start uses next to each other, see
//! bench/start-order/README.md. The linker ignores names that no longer exist.
use std::env;

fn main() {
    const LIST: &str = "bench/start-order/start.ld";
    println!("cargo::rerun-if-changed={LIST}");
    println!("cargo::rerun-if-changed=build.rs");
    let is = |name: &str, value: &str| env::var(name).is_ok_and(|v| v == value);
    if !is("PROFILE", "release") || !is("CARGO_CFG_TARGET_ENV", "musl") {
        return;
    }
    let list = format!("{}/{LIST}", env::var("CARGO_MANIFEST_DIR").unwrap());
    // Cargo sets this only if the linker is not the C compiler.
    let direct = env::var("RUSTC_LINKER").is_ok_and(|name| name.contains("lld"));
    for argument in ["-T", &list] {
        if !direct {
            println!("cargo::rustc-link-arg-bins=-Xlinker");
        }
        println!("cargo::rustc-link-arg-bins={argument}");
    }
}
