//! Profiles of the host's security modules. Bolt selects an AppArmor profile
//! that an administrator has loaded. It never loads one itself.
use super::capabilities::Privileges;
use anyhow::{bail, ensure, Context, Result};
use std::{fs, io};

const UNCONFINED: &str = "unconfined";

/// Parse `apparmor=PROFILE`.
pub(super) fn profile(name: &str) -> Result<String> {
    ensure!(
        !name.is_empty()
            && name.len() <= 4096
            && !name.contains(|c: char| c.is_whitespace() || c.is_control()),
        "invalid AppArmor profile name {name:?}"
    );
    Ok(name.into())
}

/// Parse `label=VALUE`. Bolt does not give containers an SELinux label, so
/// turning labels off is the only request it can honor.
pub(super) fn label(value: &str) -> Result<()> {
    ensure!(
        value == "disable",
        "Bolt does not set SELinux labels, so only label=disable is supported"
    );
    Ok(())
}

/// Enter the profile when this process executes the container's program.
pub(super) fn enter_on_exec(privileges: &Privileges) -> Result<()> {
    let Some(name) = privileges.apparmor.as_deref().filter(|n| *n != UNCONFINED) else {
        return Ok(());
    };
    match fs::write(
        "/proc/thread-self/attr/apparmor/exec",
        format!("exec {name}"),
    ) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !enabled() => {
            bail!("AppArmor is not enabled on this host")
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            bail!("the AppArmor profile {name:?} is not loaded on this host")
        }
        Err(e) => Err(e).with_context(|| format!("selecting the AppArmor profile {name:?}")),
    }
}

fn enabled() -> bool {
    fs::metadata("/proc/thread-self/attr/apparmor/exec").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_carry_another_command() {
        for name in ["docker-default", "unconfined", "/usr/bin/app//child"] {
            assert_eq!(profile(name).unwrap(), name);
        }
        for name in ["", "a b", "a\nexec b", "a\0"] {
            assert!(profile(name).is_err(), "{name:?}");
        }
        assert!(label("disable").is_ok());
        assert!(label("type:container_t").is_err());
    }
}
