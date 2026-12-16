//! PID 1 of the Linux VM inside Bolt for macOS.
//!
//! The initial RAM disk holds only this program and the kernel modules for the
//! disks and sockets. It mounts the read-only system image, starts the
//! unprivileged agent and tells the Mac that the engine is ready. There is no
//! shell and no polling between power-on and the first request.
#[cfg(target_os = "linux")]
mod agent;
#[cfg(target_os = "linux")]
mod boot;
mod policy;
#[cfg(target_os = "linux")]
mod sys;

#[cfg(target_os = "linux")]
fn main() {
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
