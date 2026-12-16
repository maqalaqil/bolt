//! Docker's capability options. Every capability applies only to resources of
//! the container's own namespaces, so even the full set gives container root
//! no more access to the host than the launching account already has.
use anyhow::{Context, Result};

const NAMES: [&str; 41] = [
    "CHOWN",
    "DAC_OVERRIDE",
    "DAC_READ_SEARCH",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
    "SETPCAP",
    "LINUX_IMMUTABLE",
    "NET_BIND_SERVICE",
    "NET_BROADCAST",
    "NET_ADMIN",
    "NET_RAW",
    "IPC_LOCK",
    "IPC_OWNER",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_CHROOT",
    "SYS_PTRACE",
    "SYS_PACCT",
    "SYS_ADMIN",
    "SYS_BOOT",
    "SYS_NICE",
    "SYS_RESOURCE",
    "SYS_TIME",
    "SYS_TTY_CONFIG",
    "MKNOD",
    "LEASE",
    "AUDIT_WRITE",
    "AUDIT_CONTROL",
    "SETFCAP",
    "MAC_OVERRIDE",
    "MAC_ADMIN",
    "SYSLOG",
    "WAKE_ALARM",
    "BLOCK_SUSPEND",
    "AUDIT_READ",
    "PERFMON",
    "BPF",
    "CHECKPOINT_RESTORE",
];
pub(super) const ALL: u64 = (1 << NAMES.len()) - 1;
/// CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, SETGID, SETUID, SETPCAP,
/// NET_BIND_SERVICE, NET_RAW, SYS_CHROOT, MKNOD, AUDIT_WRITE and SETFCAP.
pub(super) const DEFAULT: u64 = 0xa80425fb;

/// How much a container may do inside its own namespaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Privileges {
    pub add: Vec<String>,
    pub drop: Vec<String>,
    pub privileged: bool,
    pub no_new_privileges: bool,
    pub seccomp: super::seccomp::Choice,
    /// Leave every path below /proc and /sys visible.
    pub paths_unconfined: bool,
    pub apparmor: Option<String>,
    /// SELinux labels were turned off, which is also the default.
    pub label_disabled: bool,
}

/// One validated name in Docker's canonical spelling.
pub(crate) fn name(value: &str) -> Result<String> {
    let upper = value.to_ascii_uppercase();
    let short = upper.strip_prefix("CAP_").unwrap_or(&upper);
    if short == "ALL" {
        return Ok(short.into());
    }
    bit(short)
        .map(|_| format!("CAP_{short}"))
        .with_context(|| format!("unknown capability {value:?}"))
}

pub(super) fn bit(name: &str) -> Option<u64> {
    let name = name.strip_prefix("CAP_").unwrap_or(name);
    NAMES.iter().position(|n| *n == name).map(|n| 1 << n)
}

impl Privileges {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Docker's order: ALL widens or clears the set, then drops are removed
    /// and finally explicit additions win, except that ALL respects drops.
    pub(super) fn set(&self) -> u64 {
        if self.privileged {
            return ALL;
        }
        let bits = |names: &[String]| names.iter().filter_map(|n| bit(n)).fold(0, |a, b| a | b);
        let all = |names: &[String]| names.iter().any(|n| n == "ALL");
        let (add, drop) = (bits(&self.add), bits(&self.drop));
        match (all(&self.add), all(&self.drop)) {
            (true, _) => ALL & !drop,
            (false, true) => add,
            (false, false) => DEFAULT & !drop | add,
        }
    }

    /// Parse one `--security-opt` value.
    pub(crate) fn security(&mut self, option: &str) -> Result<()> {
        let (key, value) = option.split_once(['=', ':']).unwrap_or((option, "true"));
        if key == "seccomp" {
            self.seccomp = super::seccomp::Choice::parse(value)?;
            return Ok(());
        }
        match key {
            "systempaths" => {
                anyhow::ensure!(value == "unconfined", "expected systempaths=unconfined");
                self.paths_unconfined = true;
            }
            "apparmor" => self.apparmor = Some(super::labels::profile(value)?),
            "label" => {
                super::labels::label(value)?;
                self.label_disabled = true;
            }
            "no-new-privileges" => {
                self.no_new_privileges = value
                    .parse()
                    .ok()
                    .with_context(|| format!("invalid security option {option:?}"))?;
            }
            _ => anyhow::bail!(
                "unsupported security option {option:?}, expected seccomp, apparmor, label, systempaths or no-new-privileges"
            ),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(add: &[&str], drop: &[&str]) -> u64 {
        let names = |list: &[&str]| list.iter().map(|n| name(n).unwrap()).collect();
        Privileges {
            add: names(add),
            drop: names(drop),
            ..Default::default()
        }
        .set()
    }

    #[test]
    fn additions_and_drops_follow_docker() {
        assert_eq!(set(&[], &[]), DEFAULT);
        assert_eq!(set(&["net_admin"], &[]), DEFAULT | 1 << 12);
        assert_eq!(set(&[], &["CAP_CHOWN"]), DEFAULT & !1);
        assert_eq!(set(&["NET_BIND_SERVICE"], &["all"]), 1 << 10);
        assert_eq!(set(&["ALL"], &["SYS_ADMIN"]), ALL & !(1 << 21));
        assert_eq!(set(&[], &["ALL"]), 0);
        assert!(name("NET").is_err() && name("").is_err());
        let default = NAMES
            .iter()
            .filter(|n| DEFAULT & bit(n).unwrap() != 0)
            .count();
        assert_eq!(default, 14);
    }

    #[test]
    fn only_known_security_options_are_accepted() {
        let mut p = Privileges::default();
        for (option, expected) in [
            ("no-new-privileges", true),
            ("no-new-privileges:false", false),
            ("no-new-privileges=true", true),
        ] {
            p.security(option).unwrap();
            assert_eq!(p.no_new_privileges, expected);
        }
        p.security("seccomp:unconfined").unwrap();
        assert_eq!(p.seccomp, crate::runtime::seccomp::Choice::Unconfined);
        p.security("systempaths=unconfined").unwrap();
        assert!(p.paths_unconfined);
        for option in [
            "seccomp=x",
            "seccomp",
            "no-new-privileges:maybe",
            "systempaths",
            "systempaths=confined",
            "",
        ] {
            assert!(p.security(option).is_err(), "{option}");
        }
    }
}
