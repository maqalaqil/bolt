//! Fill in the ID maps of a new user namespace from outside.
use super::config::{Linux, Mapping};
use anyhow::{ensure, Context, Result};
use std::{fs, process::Command, process::Stdio};

/// The range that the first user namespace of a host has.
const EVERY_ID: u32 = u32::MAX;

/// True in the host's own user namespace, outside of every container.
pub(super) fn on_host() -> bool {
    fs::read_to_string("/proc/self/uid_map").is_ok_and(|map| {
        map.split_ascii_whitespace()
            .eq(["0", "0", &EVERY_ID.to_string()])
    })
}

/// Root may map any ID of its own namespace. Other accounts may map their
/// own ID, and the distribution's setuid helpers add the delegated ranges.
pub(super) fn install(pid: libc::pid_t, linux: &Linux) -> Result<()> {
    // SAFETY: these calls have no arguments or failure mode.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let maps = [
        ("uid", uid, &linux.uid_mappings, "/usr/bin/newuidmap"),
        ("gid", gid, &linux.gid_mappings, "/usr/bin/newgidmap"),
    ];
    for (kind, own, mappings, helper) in maps {
        let file = format!("/proc/{pid}/{kind}_map");
        let alone = matches!(mappings[..], [Mapping { host, size: 1, .. }] if host == own);
        let result = if uid == 0 || alone {
            if uid != 0 && kind == "gid" {
                fs::write(format!("/proc/{pid}/setgroups"), "deny")
                    .context("denying supplementary groups")?;
            }
            fs::write(&file, lines(mappings)).map_err(Into::into)
        } else {
            run(helper, pid, mappings)
        };
        result.with_context(|| format!("setting {kind}Mappings"))?;
    }
    Ok(())
}

fn lines(mappings: &[Mapping]) -> String {
    let line = |m: &Mapping| format!("{} {} {}\n", m.container, m.host, m.size);
    mappings.iter().map(line).collect()
}

fn run(helper: &str, pid: libc::pid_t, mappings: &[Mapping]) -> Result<()> {
    let numbers = mappings.iter().flat_map(|m| [m.container, m.host, m.size]);
    let output = Command::new(helper)
        .env_clear()
        .stdin(Stdio::null())
        .arg(pid.to_string())
        .args(numbers.map(|number| number.to_string()))
        .output()
        .with_context(|| format!("starting {helper} for the delegated IDs"))?;
    let message = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "{helper}: {}", message.trim());
    Ok(())
}
