//! PID 1 of the Linux VM inside Bolt for macOS.
//!
//! The initial RAM disk holds only this program and the kernel modules for the
//! disks and sockets. It mounts the read-only system image, starts the
//! unprivileged agent and tells the Mac that the engine is ready. There is no
//! shell and no polling between power-on and the first request.
#[cfg(target_os = "linux")]
mod account;
#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod boot;
#[cfg(target_os = "linux")]
mod docker;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod idmap;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod names;
#[cfg(any(target_os = "linux", test))]
mod policy;
#[cfg(target_os = "linux")]
mod ports;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod pump;
#[cfg(target_os = "linux")]
mod rosetta;
#[cfg(target_os = "linux")]
mod shares;
#[cfg(target_os = "linux")]
mod ssh;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod storage;
#[cfg(target_os = "linux")]
mod sys;

#[cfg(target_os = "linux")]
fn main() {
    // The system image installs this program again as the two mapping helpers.
    let mut arguments = std::env::args();
    let called = arguments.next().unwrap_or_default();
    let program = called.rsplit('/').next().unwrap_or_default();
    if matches!(program, "newuidmap" | "newgidmap") {
        if let Err(error) = idmap::run(program, &arguments.collect::<Vec<_>>()) {
            eprintln!("{program}: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::process::id() != 1 {
        eprintln!("bolt-guest is the init process of Bolt's private Linux VM.");
        std::process::exit(2);
    }
    if let Err(error) = boot::run() {
        eprintln!("Bolt Linux could not start: {error}");
    }
    boot::shutdown();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("bolt-guest runs inside Linux. Only its request policy is testable here.");
}
