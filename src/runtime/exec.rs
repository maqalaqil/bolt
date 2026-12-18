//! A short-lived, single-threaded helper enters the running job's namespaces.
//! setns changes the PID namespace only for *future* children. CLONE_PARENT
//! makes the new payload a direct child of our launcher, so the normal pidfd,
//! waitpid and cancellation paths remain its only owners.
use super::{
    accounts, check, close_except, identity, privileges, process_for, seccomp::Filter, Child, Job,
};
use crate::exec::Options;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    io,
    mem::size_of,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    time::{Duration, Instant},
};

/// The helper's exit status when the cgroup of the container's first process
/// began to pass controllers on between looking it up and the clone.
const BUSY: i32 = 124;
/// How long a container may take to move its processes out of that cgroup.
const MOVING: Duration = Duration::from_millis(200);

/// Marks an exec that met a container dividing its cgroup. The command has not
/// started and can be tried again.
#[derive(Debug)]
struct Moving;

impl std::fmt::Display for Moving {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the container is still dividing its cgroup")
    }
}

/// When to try such an exec again. The callers serve other containers from the
/// same thread, so they come back at `next` and never sleep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Retry {
    since: Instant,
    pub(crate) next: Instant,
}

impl Retry {
    /// None if the error is final or the container has had enough time.
    pub(crate) fn after(error: &anyhow::Error, last: Option<Self>, now: Instant) -> Option<Self> {
        if !error.is::<Moving>() {
            return None;
        }
        let since = last.filter(|r| r.active(now)).map_or(now, |r| r.since);
        let elapsed = now - since;
        let pause = (elapsed / 2).clamp(Duration::from_millis(1), Duration::from_millis(20));
        (elapsed < MOVING).then(|| Self {
            since,
            next: (now + pause).min(since + MOVING),
        })
    }

    /// False for a retry that its client abandoned.
    pub(crate) fn active(&self, now: Instant) -> bool {
        now < self.since + 2 * MOVING
    }
}

/// Tests keep an exec in the retry while this file exists. The kernel refuses
/// for microseconds only. Release builds do not contain this.
fn held_busy() -> bool {
    cfg!(debug_assertions)
        && std::env::var_os("BOLT_TEST_EXEC_BUSY")
            .is_some_and(|f| std::path::Path::new(&f).exists())
}

// CLONE_PARENT makes the launcher responsible for the new PID immediately.
// Have the kernel publish it before the command can run. If the helper is
// killed just after clone, no userspace send or acknowledgement can be lost.
#[repr(C)]
struct Outcome {
    pid: libc::pid_t,
    error: [u8; 256],
}

struct Handoff(*mut Outcome);

impl Handoff {
    fn new() -> io::Result<Self> {
        // SAFETY: an anonymous mapping is page-aligned, zero-filled and
        // shared only with our immediate fork and its short pre-exec path.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size_of::<Outcome>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(ptr.cast()))
    }

    fn pid_slot(&self) -> *mut libc::pid_t {
        // SAFETY: a live mapping is retained by the helper through clone.
        unsafe { std::ptr::addr_of_mut!((*self.0).pid) }
    }

    fn report_error(&self, error: &anyhow::Error) {
        let message = format!("{error:#}");
        // SAFETY: only the helper writes on a failed setup. The parent
        // cannot read the mapping until it has waited for the helper.
        unsafe {
            let buf = &mut (*self.0).error;
            let len = buf.len().min(message.len());
            buf[..len].copy_from_slice(&message.as_bytes()[..len]);
        }
    }

    fn result(&self) -> Result<libc::pid_t> {
        // SAFETY: called after waitpid. No concurrent writer remains.
        let outcome = unsafe { self.0.read_volatile() };
        if outcome.pid > 1 {
            return Ok(outcome.pid);
        }
        let msg = String::from_utf8_lossy(&outcome.error);
        let msg = msg.trim_end_matches('\0');
        ensure!(!msg.is_empty(), "exec helper exited without a PID");
        anyhow::bail!("cannot start exec: {msg}")
    }
}

impl Drop for Handoff {
    fn drop(&mut self) {
        // SAFETY: releases only this process's own mapping.
        unsafe {
            libc::munmap(self.0.cast(), size_of::<Outcome>());
        }
    }
}

/// Enter one daemon-owned project before cloning a fresh set of container
/// namespaces. The daemon never changes namespaces. The disposable helper
/// can configure both the bridge and its descendant's private veth peer.
pub(super) fn bridge_child(
    owner: &OwnedFd,
    flags: i32,
    group: Option<RawFd>,
    link: &mut Option<crate::network::Link>,
) -> Result<libc::pid_t> {
    ensure!(link.is_some(), "missing bridge mapping barrier");
    let handoff = Handoff::new()?;
    // A namespace made ahead of time, owned by the same user namespace.
    let pooled = (flags & libc::CLONE_NEWNET != 0 && identity::namespace_flag() == 0)
        .then(crate::network::pool::take)
        .flatten();
    // SAFETY: the single-threaded runtime owns all descriptors and waits
    // synchronously. Only the nested child returns into launch().
    let helper = unsafe { libc::fork() };
    check(helper).context("forking bridge launcher")?;
    if helper == 0 {
        let launch = || -> Result<libc::pid_t> {
            // SAFETY: owner is a pidfd held by the selected project. Joining
            // both namespaces is atomic and failure never falls back.
            check(unsafe {
                libc::setns(
                    owner.as_raw_fd(),
                    identity::namespace_flag() | libc::CLONE_NEWNET,
                )
            })
            .context("joining the network")?;
            let Some(fresh) = &pooled else {
                return clone_sibling(flags, group, &handoff).context("cloning bridge container");
            };
            // SAFETY: a namespace handle; failure never falls back.
            check(unsafe { libc::setns(fresh.as_raw_fd(), libc::CLONE_NEWNET) })
                .context("entering a fresh network")?;
            let pid = clone_sibling(flags & !libc::CLONE_NEWNET, group, &handoff)
                .context("cloning bridge container")?;
            if pid != 0 {
                // Back to the bridge, to plug the container in.
                // SAFETY: as above.
                check(unsafe { libc::setns(owner.as_raw_fd(), libc::CLONE_NEWNET) })
                    .context("joining the network")?;
            }
            Ok(pid)
        };
        match launch() {
            Ok(0) => return Ok(0),
            Ok(pid) => {
                if let Err(e) = link
                    .take()
                    .context("missing bridge peer")
                    .and_then(|l| l.attach(pid))
                {
                    // The daemon already owns this child. Closing both ends
                    // without the ready byte prevents the payload running.
                    eprintln!("bolt: attaching a network: {e:#}");
                    unsafe { libc::_exit(125) }
                }
                unsafe { libc::_exit(0) }
            }
            Err(e) => {
                handoff.report_error(&e);
                unsafe { libc::_exit(125) }
            }
        }
    }
    drop(link.take());
    drop(pooled);
    let mut status = 0;
    loop {
        // SAFETY: only wait for the direct helper just forked above.
        if unsafe { libc::waitpid(helper, &mut status, 0) } == helper {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    let pid = handoff
        .result()
        .context("launching a connected container")?;
    if status != 0 {
        // SAFETY: CLONE_PARENT made this our direct unreaped child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            while libc::waitpid(pid, std::ptr::null_mut(), 0) < 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
        anyhow::bail!("could not attach container to its network");
    }
    Ok(pid)
}

impl Child {
    /// The caller must have observed successful startup of this exact job.
    /// Neither a name lookup nor a PID supplied by a client can select it.
    /// `Retry` tells from an error whether and when to call this again.
    pub(crate) fn spawn_exec(
        &self,
        job: &Job,
        options: &Options,
        stdio: &[OwnedFd; 3],
    ) -> Result<Self> {
        self.spawn_command(job, options, stdio, None)
    }

    pub(crate) fn spawn_probe(
        &self,
        job: &Job,
        options: &Options,
        stdio: &[OwnedFd; 3],
        deadline: Instant,
    ) -> Result<Self> {
        self.spawn_command(job, options, stdio, Some(deadline))
    }

    /// The cgroup that a command starts in. A privileged container that passes
    /// controllers to its children may not have processes in its own cgroup,
    /// so the command joins the one of the first process.
    fn exec_group(&self, job: &Job) -> Result<Option<OwnedFd>> {
        if job.privileges.privileged && held_busy() {
            return Err(io::Error::from_raw_os_error(libc::EBUSY).into());
        }
        let Some(group) = &self.group else {
            return Ok(None);
        };
        let member = job.privileges.privileged.then_some(self.pid);
        group.open(member).map(Some)
    }

    /// The short-lived process that enters the container, and the command that
    /// it clones there. Returns the exit status of either.
    fn help(
        &self,
        job: &Job,
        options: &Options,
        stdio: &[OwnedFd; 3],
        probe_deadline: Option<Instant>,
        target: &OwnedFd,
        handoff: &Handoff,
    ) -> i32 {
        let result = self.exec_group(job).and_then(|group| {
            let group = group.as_ref().map(AsRawFd::as_raw_fd);
            join(target, job, group, handoff)
        });
        match result {
            Ok(0) => self
                .group
                .as_ref()
                .filter(|group| group.private_view())
                .map_or(Ok(()), |_| enter_cgroup_view(target))
                .and_then(|()| payload(job, options, stdio, probe_deadline))
                .unwrap_or_else(|e| {
                    eprintln!("bolt: exec: {e:#}");
                    125
                }),
            Ok(_) => 0,
            Err(e) => {
                handoff.report_error(&e);
                let cause = e.downcast_ref::<io::Error>();
                let busy = cause.and_then(io::Error::raw_os_error) == Some(libc::EBUSY);
                if busy {
                    BUSY
                } else {
                    125
                }
            }
        }
    }

    fn spawn_command(
        &self,
        job: &Job,
        options: &Options,
        stdio: &[OwnedFd; 3],
        probe_deadline: Option<Instant>,
    ) -> Result<Self> {
        options.validate()?;
        ensure!(self.code.is_none(), "container has exited");
        ensure!(
            stdio.iter().all(|fd| fd.as_raw_fd() >= 3),
            "invalid exec descriptors"
        );
        let start = Instant::now();
        // The scheduler may already own the monitored pidfd. The single
        // reaper has not waited on this child so its PID cannot be recycled.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0u32) } as i32;
        check(fd).context("opening running container pidfd")?;
        // SAFETY: pidfd_open returned a new, owned descriptor.
        let target = unsafe { OwnedFd::from_raw_fd(fd) };
        let handoff = Handoff::new()?;
        // SAFETY: as in launch(), no thread or shared descriptor table.
        // The helper and the payload always exit without unwinding into the
        // parent, even after joining a different mount namespace.
        let helper = unsafe { libc::fork() };
        check(helper).context("forking exec helper")?;
        if helper == 0 {
            let code = self.help(job, options, stdio, probe_deadline, &target, &handoff);
            unsafe { libc::_exit(code) }
        }
        // Wait only for the namespace helper. It never opens a path in the
        // container or waits for stdin, the user program or its output.
        let moving = wait_for_helper(helper)? == BUSY && job.privileges.privileged;
        let pid = match handoff.result() {
            Err(e) if moving => return Err(e.context(Moving)),
            result => result?,
        };
        Ok(Child {
            pid,
            handle: None,
            exec_group: true,
            code: None,
            start,
            // The service still owns these. Linux tears down all members
            // when its PID 1 exits, before its parent releases the locks.
            group: None,
            volumes: Vec::new(),
            scratch: None,
            out_of_memory: false,
        })
    }
}

fn wait_for_helper(helper: libc::pid_t) -> Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: waits for our own child and writes one integer.
        if unsafe { libc::waitpid(helper, &mut status, 0) } == helper {
            return Ok(libc::WEXITSTATUS(status));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error).context("waiting for exec helper");
        }
    }
}

fn join(
    target: &OwnedFd,
    job: &Job,
    group: Option<RawFd>,
    handoff: &Handoff,
) -> Result<libc::pid_t> {
    // The supervisor and shared-loopback services live in one private
    // loopback namespace. Joining it again from a nested user namespace
    // would require authority over the parent. Bridged and isolated jobs join
    // their own namespace. Never retry any subset of requested namespaces.
    let flags = identity::namespace_flag()
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWUTS
        | job.network.clone_flags()?;
    // SAFETY: a pidfd for the unreaped child, never an untrusted /proc path.
    check(unsafe { libc::setns(target.as_raw_fd(), flags) })
        .context("entering container namespaces with setns (requires Linux 5.8+)")?;
    clone_sibling(0, group, handoff).context("creating exec process in the container")
}

/// Clone a child of the launcher from its short-lived helper.
fn clone_sibling(flags: i32, group: Option<RawFd>, handoff: &Handoff) -> Result<libc::pid_t> {
    let flags = flags | libc::CLONE_PARENT | libc::CLONE_PARENT_SETTID;
    // SAFETY: fork-like clone with no shared memory, stack or TLS. The
    // parent's PID slot stays mapped until it has waited for the helper. The
    // exit signal is inherited from the helper with CLONE_PARENT. A limited
    // payload must be born in the service leaf, or fail with no fallback.
    let pid = unsafe {
        if let Some(group) = group {
            let mut args: libc::clone_args = std::mem::zeroed();
            args.flags = flags as u64 | crate::limits::CLONE_INTO_CGROUP;
            args.parent_tid = handoff.pid_slot() as u64;
            args.cgroup = group as u64;
            libc::syscall(libc::SYS_clone3, &args, std::mem::size_of_val(&args))
        } else {
            libc::syscall(
                libc::SYS_clone,
                flags | libc::SIGCHLD,
                0usize,
                handoff.pid_slot(),
                0usize,
                0usize,
            )
        }
    } as libc::pid_t;
    check(pid)?;
    Ok(pid)
}

/// Show the command the same cgroup root as the job. This has to follow the
/// clone, because the namespace hides the launcher's own cgroup.
fn enter_cgroup_view(target: &OwnedFd) -> Result<()> {
    // SAFETY: a pidfd for the unreaped child.
    check(unsafe { libc::setns(target.as_raw_fd(), libc::CLONE_NEWCGROUP) })
        .context("entering the container's cgroup namespace")
}

fn payload(
    job: &Job,
    options: &Options,
    stdio: &[OwnedFd; 3],
    probe_deadline: Option<Instant>,
) -> Result<i32> {
    // SAFETY: all descriptors are private to this child. Use only the
    // validated I/O endpoints and discard all launch and control handles.
    unsafe {
        for (index, fd) in stdio.iter().enumerate() {
            if libc::dup2(fd.as_raw_fd(), index as i32) < 0 {
                libc::_exit(125);
            }
        }
        check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0))?;
        // A dedicated session keeps cancellation scoped to this command
        // and its subprocesses, even when the service has a terminal.
        check(libc::setsid()).context("creating exec session")?;
        if options.tty.is_some() {
            // This is the supervisor's fresh slave. Zero forbids stealing
            // another session's controlling terminal.
            check(libc::ioctl(0, libc::TIOCSCTTY as _, 0)).context("attaching exec terminal")?;
        }
        check(libc::chdir(c"/".as_ptr()))?;
    }
    close_except([])?;
    let user = match &options.user {
        Some(user) => &crate::config::User::parse(user)?,
        None => &job.user,
    };
    let account = accounts::lookup(user, &job.groups)?;
    privileges::own_streams(&account)?;
    let elevated = super::capabilities::Privileges {
        privileged: true,
        ..Default::default()
    };
    let privileges = if options.privileged {
        &elevated
    } else {
        &job.privileges
    };
    for limit in &job.limits.ulimits {
        limit.apply()?;
    }
    // Extra capabilities do not change the container's own filter.
    let filter = Filter::new(&job.privileges, false)?;
    privileges::confine(Some(&account), privileges, Some(&filter))?;
    let cwd = options.cwd.as_deref().map(OsStr::new).unwrap_or(&job.cwd);
    std::env::set_current_dir(cwd).context("set working directory")?;
    let mut command = process_for(job, &account, OsStr::new(&options.argv[0]));
    command.args(&options.argv[1..]);
    if options.tty.is_some() && !job.env.iter().any(|(k, _)| k == "TERM") {
        command.env("TERM", "xterm");
    }
    for pair in &options.env {
        let (key, value) = pair.split_once('=').context("invalid exec variable")?;
        command.env(key, value);
    }
    if let Some(deadline) = probe_deadline {
        return super::probe::run(command, deadline);
    }
    let e = command.exec();
    eprintln!("bolt: exec {:?}: {e}", options.argv[0]);
    Ok(if e.kind() == io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_dividing_container_is_tried_again_and_not_for_long() {
        let start = Instant::now();
        let other = anyhow::anyhow!("no such file");
        assert!(Retry::after(&other, None, start).is_none());

        let busy = other.context(Moving);
        let first = Retry::after(&busy, None, start).unwrap();
        assert!(first.next > start);
        let mut last = first;
        let mut tries = 1;
        while let Some(retry) = Retry::after(&busy, Some(last), last.next) {
            assert!(retry.next > last.next);
            last = retry;
            tries += 1;
        }
        assert_eq!(last.next, start + MOVING);
        assert!((5..50).contains(&tries), "{tries}");

        // A later request does not inherit the time of an abandoned one.
        let later = start + 2 * MOVING;
        assert!(!first.active(later));
        assert!(Retry::after(&busy, Some(first), later).is_some());
    }
}
