//! `bolt-engine`: start and stop Bolt's WSL 2 guest as a Docker endpoint for
//! Windows programs, at `\\.\pipe\bolt_engine`.
#[cfg(windows)]
mod engine;
#[cfg_attr(not(windows), allow(dead_code))]
mod guest;
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "../../src/relay/mux.rs"]
mod mux;
#[cfg(windows)]
mod pipe;

fn main() {
    #[cfg(windows)]
    if let Err(error) = engine::command(std::env::args().skip(1).collect()) {
        eprintln!("bolt-engine: {error}");
        std::process::exit(1);
    }
    #[cfg(not(windows))]
    eprintln!("bolt-engine controls Bolt on Windows. On Linux use bolt serve.");
}
