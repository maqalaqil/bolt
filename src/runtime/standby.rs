//! A fresh, single-use PID 1 for an offline API job. Only the image and
//! filesystem options are fixed during preparation. The launcher supplies
//! the complete command and its private pipes just once, at dispatch.
use super::{check, layer::Discarded, Capture, Child, Job};
use crate::{exec, pool::Gate};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    net::Shutdown,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_FRAME: usize = 32 * 1024;
const READY: u8 = b'R';
// The worker must start as PID 1 in its final user namespace. Let it do
// the remaining setup itself, outside the single-threaded API loop.
const INITIAL: i32 = libc::CLONE_NEWPID;
const REMAINING: i32 = (super::PRIVATE_NAMESPACES & !INITIAL) | libc::CLONE_NEWNET;

pub(crate) struct Worker {
    child: Child,
    channel: UnixStream,
    image: PathBuf,
    read_only: bool,
    scratch_mb: Option<u32>,
    ready: bool,
    layer: Option<std::fs::File>,
    expect_layer: bool,
    retained: bool,
}

/// Only the options that a worker needs before it receives its command.
fn template(job: &Job, (args, env, cwd, hostname): Command) -> Job {
    Job {
        restart_layer: job.restart_layer.as_ref().map(|_| Default::default()),
        args,
        user: Default::default(),
        groups: Vec::new(),
        privileges: Default::default(),
        env,
        cwd,
        hostname,
        read_only: job.read_only,
        init: false,
        scratch_mb: job.scratch_mb,
        disk: None,
        entrypoint: None,
        clear_cmd: false,
        trace: false,
        mounts: Vec::new(),
        prepared: Vec::new(),
        snapshot: None,
        limits: Default::default(),
        network: Default::default(),
    }
}

fn validate(job: &Job) -> Result<()> {
    ensure!(
        job.user.is_root()
            && job.groups.is_empty()
            && job.privileges.is_default()
            && !job.network.enabled()
            && job.mounts.is_empty()
            && job.limits.is_empty()
            && job.snapshot.is_none()
            && !job.init
            && !job.trace,
        "standby requires a root container user and an offline job without mounts, limits, snapshots, init or tracing"
    );
    ensure!(
        !job.args.is_empty() && !job.cwd.is_empty(),
        "unresolved job"
    );
    ensure!(
        !job.restart_layer
            .as_ref()
            .is_some_and(|layer| layer.saved()),
        "standby cannot restore an existing layer"
    );
    Ok(())
}

impl Worker {
    // A refill may be triggered by a container with a saved root. Only
    // copy the image and filesystem options. A blank layer also prevents
    // the disk fallback from using a volatile overlay for a future restart.
    fn blank_root(read_only: bool, scratch_mb: Option<u32>, retained: bool) -> Job {
        Job {
            read_only,
            scratch_mb,
            restart_layer: retained.then(Default::default),
            ..Job::default()
        }
    }

    pub(crate) fn prepare(
        image: &Path,
        read_only: bool,
        scratch_mb: Option<u32>,
        retained: bool,
    ) -> Result<Self> {
        // The options belong to another container. Its own layer must never
        // be replaced by, or shared with, the one prepared here.
        let job = &Self::blank_root(read_only, scratch_mb, retained);
        let account = super::prepare_identity(image, job)?;
        let scratch = super::writable_layer(image, job)?;
        let disk = scratch.as_ref().and_then(|directory| directory.relative());
        let (channel, peer) = UnixStream::pair()?;
        ensure!(
            channel.as_raw_fd() >= 3 && peer.as_raw_fd() >= 3,
            "standby requires open standard descriptors"
        );
        channel.set_nonblocking(true)?;
        // SAFETY: these are the same real IDs used by the regular launcher.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let flags = super::identity::namespace_flag() | INITIAL;
        let mut group = crate::limits::spare::take();
        let (mut pid, mut handle) = super::clone_job(flags, true, group.as_ref());
        if pid < 0 && group.take().is_some() {
            (pid, handle) = super::clone_job(flags, true, None);
        }
        check(pid).context("creating standby worker")?;
        if pid == 0 {
            drop(channel);
            let code = serve(peer, image, (job, disk), account, (uid, gid)).unwrap_or(125);
            // SAFETY: never unwind through, or run destructors for, the
            // launcher's copy of other jobs and their inherited descriptors.
            unsafe { libc::_exit(code) }
        }
        Ok(Self {
            child: Child {
                exec_group: false,
                handle,
                pid,
                code: None,
                group,
                volumes: Vec::new(),
                scratch,
                out_of_memory: false,
                start: Instant::now(),
            },
            channel,
            image: image.to_owned(),
            read_only: job.read_only,
            scratch_mb: job.scratch_mb,
            ready: false,
            layer: None,
            expect_layer: !job.read_only,
            retained: job.restart_layer.is_some(),
        })
    }

    // Cancellation is only available before dispatch, which consumes the
    // Worker. Child still owns the PID and reaps it, even if signalling fails.
    pub(crate) fn cancel(&self) {
        let _ = self.child.signal(libc::SIGKILL);
    }

    // Drop the control socket and pidfd immediately, including on EMFILE.
    // Child still owns the unreaped PID until the API polls it or shuts down.
    pub(crate) fn retire(mut self) -> (Child, Option<Discarded>) {
        self.cancel();
        // Closing a channel also closes a mount in it, and waits for the disk
        // then. Let nothing more in, and take out what is there.
        let _ = self.channel.shutdown(Shutdown::Both);
        let _ = self.ready();
        self.child.handle = None;
        let discarded = self.child.scratch.take().filter(|_| self.retained);
        let discarded = discarded.map(|directory| {
            directory.keep();
            Discarded {
                path: directory.path().to_owned(),
                root: self.layer.take(),
            }
        });
        (self.child, discarded)
    }

    pub(crate) fn pid(&self) -> libc::pid_t {
        self.child.pid()
    }

    pub(crate) fn ready(&mut self) -> io::Result<bool> {
        if !self.ready && self.expect_layer {
            match exec::receive_fds::<1>(&self.channel) {
                Ok([fd]) => {
                    self.layer = Some(fd.into());
                    self.ready = true;
                }
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
                {
                    return Ok(false)
                }
                Err(e) => return Err(io::Error::other(e)),
            }
        }
        if !self.ready {
            let mut byte = [0];
            match self.channel.read_exact(&mut byte) {
                Ok(()) if byte[0] == READY => self.ready = true,
                Ok(()) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bad readiness byte",
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// On any error the caller has to retire the worker and still owns
    /// everything needed to launch the job normally. No payload can run
    /// before the one-byte message carrying all three descriptors.
    pub(crate) fn dispatch(
        mut self,
        image: &Path,
        job: &Job,
        capture: &Capture,
        gate: &Gate,
    ) -> Result<Child, Box<Self>> {
        if self.assign(image, job, capture, gate).is_err() {
            return Err(Box::new(self));
        }
        // Committed. Never report failure or retry after the send.
        if let (Some(layer), Some(root)) = (&job.restart_layer, self.layer.take()) {
            layer.hold(self.child.scratch.clone());
            layer.save(root);
        }
        Ok(self.child)
    }

    fn assign(&mut self, image: &Path, job: &Job, capture: &Capture, gate: &Gate) -> Result<()> {
        validate(job)?;
        ensure!(
            self.ready
                && self.image.as_os_str() == image.as_os_str()
                && self.read_only == job.read_only
                && self.scratch_mb == job.scratch_mb
                && self.retained == job.restart_layer.is_some(),
            "standby worker does not match this job"
        );
        ensure!(
            !capture.tty && capture.stdin.is_none(),
            "standby requires output pipes only"
        );
        let ack = gate
            .immediate_ack()
            .context("standby requires an immediate gate")?;
        let fds = [capture.stdout.as_raw_fd(), capture.stderr.as_raw_fd(), ack];
        ensure!(fds.iter().all(|fd| *fd >= 3), "invalid standby descriptors");
        send_command(&mut self.channel, job)?;
        self.child.start = Instant::now();
        exec::send_fds_raw(&self.channel, fds)
    }
}

fn send_command(channel: &mut UnixStream, job: &Job) -> Result<()> {
    // Serialize into a bounded slice. Even an oversized image environment
    // cannot force an unbounded extra allocation in the launcher.
    let mut frame = [0; MAX_FRAME + 4];
    let mut body = &mut frame[4..];
    serde_json::to_writer(&mut body, &(&job.args, &job.env, &job.cwd, &job.hostname))
        .context("standby command exceeds 32 KiB")?;
    let len = MAX_FRAME - body.len();
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    channel.write_all(&frame[..4 + len])?;
    Ok(())
}

type Command = (Vec<OsString>, Vec<(OsString, OsString)>, OsString, String);

fn receive_command(channel: &mut UnixStream) -> Result<Command> {
    let mut length = [0; 4];
    channel.read_exact(&mut length)?;
    let len = u32::from_be_bytes(length) as usize;
    ensure!((1..=MAX_FRAME).contains(&len), "invalid standby frame size");
    let mut body = vec![0; len];
    channel.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

fn serve(
    mut channel: UnixStream,
    image: &Path,
    (options, disk): (&Job, Option<super::scratch::Disk>),
    account: Option<super::Account>,
    (uid, gid): (u32, u32),
) -> Result<i32> {
    super::die_with_parent()?;
    super::close_except([channel.as_raw_fd() as u32])?;
    // SAFETY: this disposable PID 1 already has its own user namespace.
    // No mount, image access or command handling until every remaining
    // namespace is private. A failed unshare aborts this worker.
    check(unsafe { libc::unshare(REMAINING) }).context("isolating standby namespaces")?;
    if !super::identity::mapped() {
        super::map_identity(uid, gid)?;
    }
    // SAFETY: umask has no failure mode.
    unsafe { libc::umask(0o022) };
    Capture::start_session()?;
    // Writable workers transfer a private root instead of the ready byte.
    // Send only once all setup succeeds, before accepting any client command.
    super::setup_root(image, options, true, None, disk, false)?;
    if options.read_only {
        channel.write_all(&[READY])?;
    } else {
        super::layer::publish_root(&channel, c"/")?;
    }

    let job = template(options, receive_command(&mut channel)?);
    ensure!(
        !job.args.is_empty() && !job.cwd.is_empty(),
        "unresolved standby command"
    );
    let [stdout, stderr, ack] = exec::receive_fds::<3>(&channel)?;
    drop(channel);
    let gate = Gate::from_immediate_ack(ack);
    Capture {
        stdin: None,
        stdout,
        stderr,
        tty: false,
    }
    .install()?;
    // From this point stderr belongs to this job. Report setup failures
    // through its log just as the ordinary child does.
    super::set_hostname(&job.hostname)
        .map_err(anyhow::Error::from)
        .and_then(|()| super::run_payload(&job, account, None, Instant::now(), Some(gate), false))
        .inspect_err(|e| eprintln!("bolt: {e:#}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{fs::File, os::unix::ffi::OsStringExt};

    // Exercise the wire protocol without cloning from a threaded test
    // process. A child with a recorded exit status never signals or waits.
    pub(crate) fn fixture() -> Result<(Worker, UnixStream, Job)> {
        let (_, mut job) = crate::job_from(vec!["test".into(), "/bin/true".into()])?;
        job.cwd = "/".into();
        let (channel, peer) = UnixStream::pair()?;
        channel.set_nonblocking(true)?;
        let worker = Worker {
            child: Child {
                pid: 0,
                handle: None,
                code: Some(0),
                exec_group: false,
                group: None,
                volumes: Vec::new(),
                scratch: None,
                out_of_memory: false,
                start: Instant::now(),
            },
            channel,
            image: "image".into(),
            read_only: job.read_only,
            scratch_mb: job.scratch_mb,
            ready: false,
            layer: None,
            expect_layer: false,
            retained: false,
        };
        Ok((worker, peer, job))
    }

    #[test]
    fn refill_roots_are_independent_and_cannot_receive_a_restart() -> Result<()> {
        let mut first = Worker::blank_root(false, Some(16), true);
        let second = Worker::blank_root(false, Some(16), true);
        assert!(first.args.is_empty() && first.env.is_empty() && first.cwd.is_empty());
        first.args.push("/bin/true".into());
        first.cwd = "/".into();
        validate(&first)?;
        first
            .restart_layer
            .as_ref()
            .unwrap()
            .save(File::open("/dev/null")?);
        assert!(validate(&first).is_err());
        assert!(!second.restart_layer.unwrap().saved());
        assert_eq!(second.scratch_mb, Some(16));
        assert!(Worker::blank_root(true, None, false)
            .restart_layer
            .is_none());
        Ok(())
    }

    #[test]
    fn readiness_requires_a_complete_setup() -> Result<()> {
        let (mut worker, peer, _) = fixture()?;
        assert!(!worker.ready()?);
        // Another test can fork right now, and its child then has a copy.
        let inherited = peer.try_clone()?;
        peer.shutdown(std::net::Shutdown::Both)?;
        assert_eq!(
            worker.ready().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        drop(inherited);
        let (mut worker, mut peer, _) = fixture()?;
        peer.write_all(b"X")?;
        assert_eq!(
            worker.ready().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        Ok(())
    }

    #[test]
    fn command_precedes_commit_and_uses_the_dispatched_values() -> Result<()> {
        let (mut worker, mut peer, mut job) = fixture()?;
        peer.write_all(&[READY])?;
        assert!(worker.ready()? && worker.ready()?);
        job.args.push(OsString::from_vec(vec![0xff]));
        job.hostname = "new-job".into();
        job.env.push(("KEY".into(), "value".into()));
        job.cwd = "/tmp".into();
        let (stdout, mut reader) = UnixStream::pair()?;
        let capture = Capture {
            stdin: None,
            stdout: stdout.into(),
            stderr: File::open("/dev/null")?.into(),
            tty: false,
        };
        let (gate, mut ack) = Gate::immediate()?;
        let dispatched = worker.dispatch(Path::new("image"), &job, &capture, &gate);
        let _child = dispatched.ok().expect("dispatch");
        assert_eq!(
            receive_command(&mut peer)?,
            (job.args, job.env, job.cwd, job.hostname)
        );
        let [out, _, tx] = exec::receive_fds::<3>(&peer)?;
        File::from(out).write_all(b"O")?;
        Gate::from_immediate_ack(tx).park()?;
        let mut buf = [0; 2];
        reader.read_exact(&mut buf[..1])?;
        ack.read_exact(&mut buf[1..])?;
        assert_eq!(&buf, b"OR");
        Ok(())
    }

    #[test]
    fn rejection_never_commits_or_consumes_the_callers_pipes() -> Result<()> {
        let (mut gate, mut ack) = Gate::immediate()?;
        let (stdout, mut reader) = UnixStream::pair()?;
        let mut capture = Capture {
            stdin: None,
            stdout: stdout.into(),
            stderr: File::open("/dev/null")?.into(),
            tty: false,
        };
        let reject =
            |change: fn(&mut Worker, &mut Job), capture: &Capture, gate: &Gate| -> Result<()> {
                let (mut worker, mut peer, mut job) = fixture()?;
                peer.write_all(&[READY])?;
                assert!(worker.ready()?);
                change(&mut worker, &mut job);
                assert!(worker
                    .dispatch(Path::new("image"), &job, capture, gate)
                    .is_err());
                assert_eq!(peer.read(&mut [0])?, 0);
                Ok(())
            };
        reject(|w, _| w.image = "other".into(), &capture, &gate)?;
        reject(|_, j| j.scratch_mb = Some(1), &capture, &gate)?;
        reject(|_, j| j.read_only = !j.read_only, &capture, &gate)?;
        reject(|_, j| j.init = true, &capture, &gate)?;
        reject(
            |_, j| j.restart_layer = Some(Default::default()),
            &capture,
            &gate,
        )?;
        reject(|_, j| j.limits.pids = Some(1), &capture, &gate)?;
        reject(|_, j| j.network.set("loopback").unwrap(), &capture, &gate)?;
        reject(|_, j| j.snapshot = Some("output".into()), &capture, &gate)?;
        reject(
            |_, j| j.args.push("x".repeat(MAX_FRAME + 1).into()),
            &capture,
            &gate,
        )?;
        let (mut held, _ack) = Gate::immediate()?;
        let _release = held.hold()?;
        reject(|_, _| {}, &capture, &held)?;
        capture.tty = true;
        reject(|_, _| {}, &capture, &gate)?;
        capture.tty = false;
        capture.stdin = Some(File::open("/dev/null")?.into());
        reject(|_, _| {}, &capture, &gate)?;
        File::from(capture.stdout).write_all(b"O")?;
        gate.park()?;
        let mut buf = [0; 2];
        reader.read_exact(&mut buf[..1])?;
        ack.read_exact(&mut buf[1..])?;
        assert_eq!(&buf, b"OR");
        Ok(())
    }
}
