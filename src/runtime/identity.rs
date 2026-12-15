//! Map namespace root to the launcher and nonzero IDs to ranges delegated
//! to that launcher. Only the distribution's mapping helpers authorize IDs.
use super::check;
use crate::config::User;
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
};

const IDS: u32 = 65536;

fn range(text: &str, login: &str, uid: u32, own_id: u32) -> Result<u32> {
    let numeric = uid.to_string();
    text.lines()
        .find_map(|line| {
            let mut parts = line.split(':');
            let name = parts.next()?;
            if name != login && name != numeric {
                return None;
            }
            let start = parts.next()?.parse::<u32>().ok()?;
            let count = parts.next()?.parse::<u32>().ok()?;
            let end = start.checked_add(IDS)?;
            (parts.next().is_none() && start > 0 && count >= IDS && !(start..end).contains(&own_id))
                .then_some(start)
        })
        .context("need 65536 contiguous subordinate IDs delegated to the current user")
}

pub(crate) struct Delegation {
    uid: u32,
    gid: u32,
    subuid: u32,
    subgid: u32,
}

impl Delegation {
    pub fn prepare(uid: u32, gid: u32) -> Result<Self> {
        ensure!(
            uid != 0,
            "non-root jobs require an unprivileged launcher with subordinate IDs"
        );
        let accounts = fs::read_to_string("/etc/passwd")?;
        let name = accounts
            .lines()
            .find_map(|record| {
                let mut fields = record.split(':');
                let name = fields.next()?;
                (fields.nth(1)?.parse::<u32>().ok()? == uid).then_some(name)
            })
            .context("no local account for subordinate UID and GID mappings")?;
        let delegated =
            |path: &str, own| -> Result<_> { range(&fs::read_to_string(path)?, name, uid, own) };
        let subuid = delegated("/etc/subuid", uid).context("checking /etc/subuid")?;
        let subgid = delegated("/etc/subgid", gid).context("checking /etc/subgid")?;
        Ok(Self {
            uid,
            gid,
            subuid,
            subgid,
        })
    }

    pub fn install(&self, pid: libc::pid_t) -> Result<()> {
        // The launcher's unreaped child owns this PID until install returns.
        // Always use the system path and a clean environment, never PATH or
        // content from an image. The helpers enforce the kernel mapping rules.
        for (kind, caller, first) in [
            ("uid", self.uid, self.subuid),
            ("gid", self.gid, self.subgid),
        ] {
            let program = format!("/usr/bin/new{kind}map");
            let status = Command::new(&program)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .arg(pid.to_string())
                .arg("0")
                .arg(caller.to_string())
                .args(["1", "1"])
                .arg(first.to_string())
                .arg(IDS.to_string())
                .status()
                .with_context(|| format!("starting {program} for non-root job"))?;
            ensure!(status.success(), "{program} failed to map subordinate IDs");
            let file = format!("/proc/{pid}/{kind}_map");
            let map = fs::read_to_string(&file)?;
            let ids = map
                .split_ascii_whitespace()
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(
                ids == [0, caller, 1, 1, first, IDS],
                "unexpected mapping in {file}"
            );
        }
        Ok(())
    }
}

// The native supervisor or API launcher has entered the project's mapped
// user namespace. Map each extent separately, as their host IDs are disjoint.
pub(super) fn install_nested(pid: libc::pid_t) -> Result<()> {
    let map = format!("0 0 1\n1 1 {IDS}\n");
    for kind in ["uid", "gid"] {
        let file = format!("/proc/{pid}/{kind}_map");
        fs::write(&file, &map).with_context(|| format!("mapping nested {kind}s"))?;
        let ids = fs::read_to_string(&file)?
            .split_ascii_whitespace()
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            ids == [0, 0, 1, 1, 1, IDS],
            "unexpected nested mapping in {file}"
        );
    }
    Ok(())
}

pub(super) struct Mapping {
    parent: UnixStream,
    child: UnixStream,
    delegation: Option<Delegation>,
}

impl Mapping {
    pub fn prepare(uid: u32, gid: u32, nested: bool) -> Result<Self> {
        let delegation = if nested {
            ensure!((uid, gid) == (0, 0), "expected the mapped project owner");
            None
        } else {
            Some(Delegation::prepare(uid, gid)?)
        };
        let (parent, child) = UnixStream::pair()?;
        Ok(Self {
            parent,
            child,
            delegation,
        })
    }

    pub fn wait(mut self) -> Result<()> {
        drop(self.parent);
        let mut ready = [0];
        self.child
            .read_exact(&mut ready)
            .context("waiting for subordinate ID mappings")?;
        ensure!(ready == [1], "invalid identity acknowledgement");
        // SAFETY: called only by the disposable PID 1 before setup.
        ensure!(
            unsafe { libc::getuid() == 0 && libc::getgid() == 0 },
            "unexpected setup identity"
        );
        Ok(())
    }

    pub fn install(mut self, pid: libc::pid_t) -> Result<()> {
        drop(self.child);
        match self.delegation {
            Some(delegation) => delegation.install(pid)?,
            None => install_nested(pid)?,
        }
        self.parent.write_all(&[1])?;
        Ok(())
    }
}

pub(super) fn switch(user: &User) -> Result<()> {
    if user.is_root() {
        return Ok(());
    }
    let (uid, gid) = (user.uid(), user.gid());
    // SAFETY: single-threaded process already in its own mapped user
    // namespace. Drop every host supplementary group and all saved root IDs.
    unsafe {
        check(libc::setgroups(0, std::ptr::null())).context("clearing supplementary groups")?;
        check(libc::setresgid(gid, gid, gid)).context("setting container GID")?;
        check(libc::setresuid(uid, uid, uid)).context("setting container UID")?;
        // Linux clears the parent-death signal when credentials change.
        super::die_with_parent()?;
        ensure!(
            libc::getuid() == uid
                && libc::geteuid() == uid
                && libc::getgid() == gid
                && libc::getegid() == gid
                && libc::getgroups(0, std::ptr::null_mut()) == 0,
            "unexpected payload identity"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_usable_ranges_for_the_calling_account_are_selected() {
        for text in [
            "other:100000:65536",
            "app:500:65536",
            "app:0:65536",
            "app:100000:65535",
            "app:4294967290:65536",
            "app:100000:65536:extra",
        ] {
            assert!(range(text, "app", 1000, 1000).is_err(), "{text}");
        }
        assert_eq!(
            range("other:5:65536\napp:100000:65536", "app", 1000, 1000).unwrap(),
            100000
        );
        assert_eq!(
            range("1000:150000:65536", "app", 1000, 2000).unwrap(),
            150000
        );
    }
}
