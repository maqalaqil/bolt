//! `newuidmap` and `newgidmap` for the private WSL guest on Windows.
#[cfg(target_os = "linux")]
#[path = "../idmap.rs"]
mod idmap;

#[cfg(target_os = "linux")]
fn main() {
    let mut arguments = std::env::args();
    let called = arguments.next().unwrap_or_default();
    let program = called.rsplit('/').next().unwrap_or_default();
    if let Err(error) = idmap::run(program, &arguments.collect::<Vec<_>>()) {
        eprintln!("{program}: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
