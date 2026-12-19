//! `bolt-import`: `bolt import` on a Mac. The engine runs in a Linux VM that
//! must never see the socket of another engine, so this program reads Docker
//! Desktop, OrbStack or Kiri on the Mac and sends every image and volume to
//! Bolt's API socket (docs/api.md, "Import images and volumes"). It shares
//! the HTTP client and the choice of what to copy with the Linux command.
#[allow(dead_code)]
#[path = "../../../src/client.rs"]
mod client;
mod migrate;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match migrate::execute(&args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("bolt: {e:#}");
            ExitCode::from(125)
        }
    }
}
