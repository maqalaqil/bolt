//! Single-use containers prepared ahead of a fixed series of identical jobs.
//! No namespace or writable state is shared between successive payloads.
use crate::{job_from, registry, runtime};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
    time::{Duration, Instant},
};

fn pipe() -> io::Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: pipe2 initializes both descriptors on success. Both are fresh,
    // individually owned, and close automatically on successful exec.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])))
    }
}

pub struct Gate {
    release: Option<File>,
    ack: File,
}
impl Gate {
    /// Only a gate with no release condition can travel to a standby worker.
    pub(crate) fn immediate_ack(&self) -> Option<RawFd> {
        self.release.is_none().then(|| self.ack.as_raw_fd())
    }

    pub(crate) fn from_immediate_ack(ack: OwnedFd) -> Self {
        Self {
            release: None,
            ack: ack.into(),
        }
    }

    /// A service never waits for release. One close-on-exec pipe carries
    /// the readiness byte and any execution failure back to its supervisor.
    pub fn immediate() -> Result<(Self, File)> {
        let (rx, ack) = pipe()?;
        let gate = Self { release: None, ack };
        ensure!(
            rx.as_raw_fd() >= 3 && gate.descriptors().all(|fd| fd >= 3),
            "services require open standard descriptors"
        );
        // SAFETY: only the supervisor reads this end. Keep child writes blocking.
        if unsafe { libc::fcntl(rx.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok((gate, rx))
    }
    /// Delay exec until the parent has secured every required process handle.
    /// Closing the writer without releasing the child cancels the launch.
    pub fn hold(&mut self) -> Result<File> {
        let (rx, release) = pipe()?;
        ensure!(
            rx.as_raw_fd() >= 3,
            "gate requires open standard descriptors"
        );
        self.release = Some(rx);
        Ok(release)
    }
    pub fn release(mut writer: File) -> io::Result<()> {
        writer.write_all(b"G")
    }
    pub fn descriptors(&self) -> impl Iterator<Item = u32> {
        let ack = self.ack.as_raw_fd() as u32;
        let release = self.release.as_ref().map(|r| r.as_raw_fd() as u32);
        // restrict closes gaps in ascending order.
        let first = release.map_or(ack, |fd| fd.min(ack));
        std::iter::once(first).chain(release.map(|fd| fd.max(ack)))
    }
    pub fn park(&mut self) -> Result<()> {
        self.ack.write_all(b"R")?;
        let Some(release) = &mut self.release else {
            return Ok(());
        };
        let mut signal = [0];
        release
            .read_exact(&mut signal)
            .context("pool ended before release")?;
        ensure!(signal == *b"G", "invalid release command");
        Ok(())
    }
    /// Say why the job does not start yet.
    pub fn waiting(&self) {
        let _ = (&self.ack).write_all(b"W");
    }
    pub fn failed(&mut self) {
        let _ = self.ack.write_all(b"X");
    }
}

struct Slot {
    child: runtime::Child,
    release: File,
    ack: File,
    ready: bool,
}

impl Slot {
    fn prepare(image: &Path, job: &runtime::Job, monitored: bool) -> Result<Self> {
        let (rx, release) = pipe()?;
        let (ack, tx) = pipe()?;
        let gate = Gate {
            release: Some(rx),
            ack: tx,
        };
        ensure!(
            gate.descriptors().all(|fd| fd >= 3),
            "pool requires open standard descriptors"
        );
        let child = runtime::spawn_gated(image, job, Some(gate), monitored)?;
        Ok(Self {
            child,
            release,
            ack,
            ready: false,
        })
    }

    fn ready(&mut self) -> Result<()> {
        if !self.ready {
            let mut byte = [0];
            self.ack
                .read_exact(&mut byte)
                .context("worker exited during setup")?;
            ensure!(byte == *b"R", "invalid readiness message");
            self.ready = true;
        }
        Ok(())
    }

    fn release(mut self, index: usize, parallel: usize) -> Result<Running> {
        // No pidfd syscall on the default serial path.
        let pidfd = if parallel > 1 {
            Some(self.child.pidfd().context("monitoring parallel worker")?)
        } else {
            None
        };
        let start = Instant::now();
        Gate::release(self.release)?;
        Ok(Running {
            child: self.child,
            ack: Some(self.ack),
            pidfd,
            start,
            index,
            exec: None,
        })
    }
}

// Until exec, watch the acknowledgement pipe. After it closes, watch the
// child itself. This keeps slow execs and long jobs off the dispatch path.
struct Running {
    child: runtime::Child,
    ack: Option<File>,
    pidfd: Option<OwnedFd>,
    start: Instant,
    index: usize,
    exec: Option<Duration>,
}

impl Running {
    fn event(&self) -> libc::pollfd {
        let fd = match &self.ack {
            Some(pipe) => pipe.as_raw_fd(),
            None => self.pidfd.as_ref().expect("parallel worker").as_raw_fd(),
        };
        watch(fd)
    }

    fn progress(&mut self) -> Result<Option<i32>> {
        if let Some(mut ack) = self.ack.take() {
            let mut byte = [0];
            loop {
                match ack.read(&mut byte) {
                    Ok(0) => self.exec = Some(self.start.elapsed()),
                    Ok(_) => ensure!(byte == *b"X", "invalid exec message"),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
                break;
            }
            // A short-lived job might already be done. Skip a second poll.
            if self.pidfd.is_some() {
                return self.child.try_wait();
            }
        }
        self.child.wait().map(Some)
    }
}

fn watch(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn wait_for_event(fds: &mut [libc::pollfd]) -> Result<()> {
    loop {
        // SAFETY: the backing slice and all watched files stay live during poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } >= 0 {
            ensure!(
                fds.iter().all(|fd| fd.revents & libc::POLLNVAL == 0),
                "invalid worker descriptor"
            );
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
}

struct Options {
    size: usize,
    runs: usize,
    parallel: usize,
    args: Vec<OsString>,
}

fn options(args: Vec<OsString>) -> Result<Options> {
    let mut args = args.into_iter().peekable();
    let mut size = 4usize;
    let mut runs = 1usize;
    let mut parallel = 1usize;
    while let Some("--size" | "--runs" | "--parallel") = args.peek().and_then(|v| v.to_str()) {
        let flag = args.next().unwrap();
        let n = args
            .next()
            .and_then(|v| v.into_string().ok())
            .context("missing pool option value")?
            .parse::<usize>()?;
        if flag == "--size" {
            size = n;
        } else if flag == "--parallel" {
            parallel = n;
        } else {
            runs = n;
        }
    }
    ensure!((1..=64).contains(&size), "pool size must be 1..=64");
    ensure!((1..=100_000).contains(&runs), "runs must be 1..=100000");
    ensure!(
        (1..=size).contains(&parallel),
        "parallel must be 1..=pool size"
    );
    Ok(Options {
        size: size.min(runs),
        runs,
        parallel: parallel.min(runs),
        args: args.collect(),
    })
}

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1000.0
}

fn stats(mut samples: Vec<Duration>) -> Value {
    if samples.is_empty() {
        return Value::Null;
    }
    samples.sort_unstable();
    let n = samples.len();
    json!({"median":(ms(samples[(n-1)/2])+ms(samples[n/2]))*0.5,"p95":ms(samples[(95*n).div_ceil(100)-1])})
}

pub fn execute(base: &Path, args: Vec<OsString>) -> Result<i32> {
    let start = Instant::now();
    let Options {
        size,
        runs,
        parallel,
        args,
    } = options(args)?;
    let (tag, mut job) = job_from(args)?;
    ensure!(
        job.snapshot.is_none(),
        "snapshot output is unsupported in pool mode"
    );
    ensure!(
        !job.network.enabled(),
        "pool workers require --network none"
    );
    ensure!(
        !job.mounts.iter().any(|mount| mount.anonymous()),
        "jobs of a pool would share an anonymous volume. Give the volume a name"
    );
    let image = registry::resolve(base, &tag)?;
    image.apply(&mut job, true)?;
    let image = image.root;
    runtime::identity::enter(base)?;
    let mut slots = VecDeque::with_capacity(size);
    for _ in 0..size {
        slots.push_back(Slot::prepare(&image, &job, parallel > 1)?);
    }
    for slot in &mut slots {
        slot.ready()?;
    }
    let initial = start.elapsed();
    let mut dispatch = Vec::with_capacity(runs);
    let mut exit = Vec::with_capacity(runs);
    let mut refill = Duration::ZERO;
    let mut stall = Duration::ZERO;
    let mut first_failure = (runs, 0);
    let mut failures = 0;
    let mut active = Vec::with_capacity(parallel);
    let mut events = Vec::with_capacity(size);
    let mut issued = 0;
    let mut prepared = size;
    let mut peak = 0;
    while !slots.is_empty() || !active.is_empty() {
        // Dispatch any prepared slot, even if an earlier refill is slower.
        while active.len() < parallel {
            let Some(index) = slots.iter().position(|slot| slot.ready) else {
                break;
            };
            let slot = slots.remove(index).expect("ready slot");
            active.push(slot.release(issued, parallel)?);
            issued += 1;
        }
        peak = peak.max(active.len());

        events.clear();
        if parallel == 1 {
            // For serial jobs the only useful event is the next worker.
            // Wait directly on its pipe instead of allocating a pidfd or polling.
            if active.is_empty() {
                let waiting = Instant::now();
                slots.front_mut().expect("pending slot").ready()?;
                stall += waiting.elapsed();
                continue;
            }
        } else {
            events.extend(active.iter().map(Running::event));
            let awaiting_refill = active.len() < parallel && !slots.is_empty();
            if awaiting_refill {
                // All remaining slots are still preparing. While at capacity
                // only child events matter, so ignore pending readiness.
                events.extend(slots.iter().map(|slot| watch(slot.ack.as_raw_fd())));
            }
            let waiting = Instant::now();
            wait_for_event(&mut events)?;
            if awaiting_refill {
                stall += waiting.elapsed();
                for (slot, event) in slots.iter_mut().zip(&events[active.len()..]) {
                    if event.revents != 0 {
                        slot.ready()?;
                    }
                }
            }
        }
        // Reverse removal keeps every unprocessed event paired with its child.
        for i in (0..active.len()).rev() {
            if parallel > 1 && events[i].revents == 0 {
                continue;
            }
            if let Some(code) = active[i].progress()? {
                let done = active.swap_remove(i);
                if code == 0 {
                    dispatch.push(done.exec.context("worker failed to exec")?);
                    exit.push(done.start.elapsed());
                } else {
                    first_failure = first_failure.min((done.index, code));
                    failures += 1;
                }
            }
        }
        while prepared < runs && slots.len() + active.len() < size {
            let prep = Instant::now();
            slots.push_back(Slot::prepare(&image, &job, parallel > 1)?);
            prepared += 1;
            refill += prep.elapsed();
        }
    }
    let total = start.elapsed();
    let summary = json!({
        "runs":runs,"size":size,"parallel":parallel,"peak_in_flight":peak,
        "successes":runs-failures,"failures":failures,
        "initial_ms":ms(initial),"refill_spawn_ms":ms(refill),"refill_wait_ms":ms(stall),
        "dispatch_to_exec_ms":stats(dispatch),"dispatch_to_exit_ms":stats(exit),
        "wall_ms":ms(total),"wall_ms_per_job":ms(total)/runs as f64,
        "successful_jobs_per_second":(runs-failures) as f64/total.as_secs_f64()
    });
    eprintln!("bolt pool: {summary}");
    Ok(first_failure.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_launch_requires_explicit_release() {
        for allow in [false, true] {
            let (mut gate, mut ack) = Gate::immediate().unwrap();
            let release = gate.hold().unwrap();
            let child = std::thread::spawn(move || gate.park());
            wait_for_event(&mut [watch(ack.as_raw_fd())]).unwrap();
            let mut byte = [0];
            ack.read_exact(&mut byte).unwrap();
            assert_eq!(byte, *b"R");
            assert!(!child.is_finished());
            if allow {
                Gate::release(release).unwrap();
            } else {
                drop(release);
            }
            assert_eq!(child.join().unwrap().is_ok(), allow);
        }
    }
    #[test]
    fn option_bounds_and_forwarding() {
        let opts = |s: &str| options(s.split_whitespace().map(OsString::from).collect());
        let parsed = opts("--parallel 3 --size 8 --runs 2 tag echo --runs 7 --parallel 6").unwrap();
        assert_eq!((parsed.size, parsed.runs, parsed.parallel), (2, 2, 2));
        assert_eq!(
            parsed.args,
            ["tag", "echo", "--runs", "7", "--parallel", "6"]
        );
        let defaults = opts("tag").unwrap();
        assert_eq!((defaults.runs, defaults.parallel), (1, 1));
        assert_eq!(opts("--runs 20 tag").unwrap().parallel, 1);
        for s in [
            "--size 0",
            "--size 65",
            "--runs 0",
            "--runs 100001",
            "--runs",
            "--parallel",
            "--parallel 0",
            "--parallel 3 --size 2",
            "--parallel 65 --size 64",
        ] {
            assert!(opts(s).is_err());
        }
    }
    #[test]
    fn poll_reports_ready_and_closed_pipes() {
        let (idle, _held) = pipe().unwrap();
        let (mut reader, mut writer) = pipe().unwrap();
        let mut events = [watch(idle.as_raw_fd()), watch(reader.as_raw_fd())];
        writer.write_all(b"R").unwrap();
        wait_for_event(&mut events).unwrap();
        assert_eq!(events[0].revents, 0);
        assert_ne!(events[1].revents & libc::POLLIN, 0);
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        drop(writer);
        wait_for_event(&mut events).unwrap();
        assert_ne!(events[1].revents & libc::POLLHUP, 0);
    }

    #[test]
    fn check_distribution() {
        let xs = (1..=20).rev().map(Duration::from_millis).collect();
        assert_eq!(stats(xs), json!({"median":10.5,"p95":19.0}));
        assert_eq!(stats(vec![]), Value::Null);
    }
}
