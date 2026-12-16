//! The final, irreversible identity change before a payload runs.
use super::{
    accounts::Account,
    capabilities::{Privileges, ALL},
    check, die_with_parent, identity,
    seccomp::Filter,
};
use anyhow::{ensure, Context, Result};
use std::io;

// Capabilities added after the oldest supported kernel.
const UNCERTAIN: u64 = ALL & !((1 << 38) - 1);

/// The capabilities of the running kernel.
pub(crate) fn known() -> u64 {
    // SAFETY: documented integer arguments.
    let supported = |cap: &u32| unsafe { libc::prctl(libc::PR_CAPBSET_READ, *cap, 0, 0, 0) } >= 0;
    (0..64)
        .take_while(supported)
        .fold(0, |set, cap| set | 1 << cap)
}

pub(crate) fn bounding(keep: u64) -> Result<()> {
    for cap in 0..64 {
        if keep & (1 << cap) != 0 {
            continue;
        }
        // SAFETY: documented integer arguments.
        if let Err(e) = check(unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) }) {
            if e.raw_os_error() == Some(libc::EINVAL) {
                break;
            }
            return Err(e).context("reducing the capability bounding set");
        }
    }
    Ok(())
}

// Linux capabilities v3: effective, permitted and inheritable, low word first.
fn set_capabilities(set: u64) -> Result<()> {
    set_capability_sets(set, set, 0)
}

pub(crate) fn set_capability_sets(effective: u64, permitted: u64, inherit: u64) -> Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    let header = Header {
        version: 0x20080522,
        pid: 0,
    };
    let sets = [effective, permitted, inherit];
    let data = [
        sets.map(|set| set as u32),
        sets.map(|set| (set >> 32) as u32),
    ];
    // SAFETY: the kernel reads the header and two three-word records.
    check(unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } as i32)
        .context("setting capabilities")?;
    Ok(())
}

/// Securebits SECURE_NOROOT and its lock.
pub(crate) const NO_ROOT: i32 = 3;

/// For trusted helpers that enter a container's namespaces but run no
/// container code. SECURE_NOROOT plus its lock stops UID zero regaining any.
pub(crate) fn drop_capabilities() -> Result<()> {
    // SAFETY: documented integer arguments to prctl.
    unsafe {
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))?;
        check(libc::prctl(libc::PR_SET_SECUREBITS, NO_ROOT, 0, 0, 0))?;
    }
    bounding(0)?;
    set_capabilities(0)
}

/// Leave only the requested capabilities and then take the payload's identity.
/// Without an account the caller stays root, to supervise and archive a
/// snapshot. Changing to another user clears every remaining capability.
/// A filter is inherited, so a second call for one container passes none.
pub(super) fn confine(
    account: Option<&Account>,
    privileges: &Privileges,
    filter: Option<&Filter>,
) -> Result<()> {
    if account.is_some() {
        super::labels::enter_on_exec(privileges)?;
    }
    // With one mapped identity no setuid program can gain anything useful.
    let sealed = privileges.no_new_privileges || !identity::mapped();
    if sealed {
        // SAFETY: documented integer arguments to prctl.
        check(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
    } else if let Some(filter) = filter {
        // Only an administrator of the namespace may install a filter that
        // setuid programs inherit. The steps below give that up.
        filter.install()?;
    }
    let set = match privileges.set() {
        // Older kernels know fewer capabilities than this program.
        set if set & UNCERTAIN != 0 => set & known(),
        set => set,
    };
    bounding(set)?;
    if let Some(account) = account {
        switch(account)?;
    }
    let root = account.is_none_or(|account| account.uid == 0);
    set_capabilities(if root { set } else { 0 })?;
    match filter {
        Some(filter) if sealed => filter.install(),
        _ => Ok(()),
    }
}

fn switch(account: &Account) -> Result<()> {
    let (uid, gid) = (account.uid, account.gid);
    // With one mapped identity the kernel denies setgroups and there is no
    // other ID to change to. The launcher already refused any other user.
    if !identity::mapped() {
        ensure!(
            uid == 0 && gid == 0,
            "only container root has a mapped identity"
        );
        return Ok(());
    }
    // SAFETY: a single-threaded process that owns its credentials, so the
    // C library's signal-based synchronization across threads is unnecessary.
    // Drop every host supplementary group and all saved root IDs.
    unsafe {
        check(libc::syscall(
            libc::SYS_setgroups,
            account.groups.len(),
            account.groups.as_ptr(),
        ) as i32)
        .context("setting supplementary groups")?;
        if gid != 0 {
            check(libc::syscall(libc::SYS_setresgid, gid, gid, gid) as i32)
                .context("setting container GID")?;
        }
        if uid != 0 {
            check(libc::syscall(libc::SYS_setresuid, uid, uid, uid) as i32)
                .context("setting container UID")?;
        }
        if uid != 0 || gid != 0 {
            // Linux clears the parent-death signal when credentials change.
            die_with_parent()?;
        }
    }
    Ok(())
}

/// Let another user reopen its own output through /dev/stdout. Only for
/// pipes and terminals that Bolt created, never for an inherited stream.
pub(super) fn own_streams(account: &Account) -> Result<()> {
    if account.uid == 0 || !identity::mapped() {
        return Ok(());
    }
    for fd in 0..=2 {
        // SAFETY: fstat initializes the buffer on success and fchown only
        // takes integers.
        unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            check(libc::fstat(fd, &mut stat))?;
            let kind = stat.st_mode & libc::S_IFMT;
            let terminal = kind == libc::S_IFCHR && libc::isatty(fd) == 1;
            if (kind == libc::S_IFIFO || terminal) && libc::fchown(fd, account.uid, account.gid) < 0
            {
                // The host's tty group can be outside the mapped range. An
                // open descriptor keeps working without this convenience.
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EPERM) {
                    return Err(error).context("passing streams to the user");
                }
            }
        }
    }
    Ok(())
}
