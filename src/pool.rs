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
    os::fd::{AsRawFd, FromRawFd},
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
    release: File,
    ack: File,
}
impl Gate {
    pub fn descriptors(&self) -> [u32; 2] {
        let mut fds = [self.release.as_raw_fd() as u32, self.ack.as_raw_fd() as u32];
        fds.sort_unstable();
        fds
    }
    pub fn park(&mut self) -> Result<()> {
        self.ack.write_all(b"R")?;
        let mut signal = [0];
        self.release
            .read_exact(&mut signal)
            .context("pool ended before release")?;
        ensure!(signal == *b"G", "invalid release command");
        Ok(())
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
    fn prepare(image: &Path, job: &runtime::Job) -> Result<Self> {
        let (rx, release) = pipe()?;
        let (ack, tx) = pipe()?;
        let gate = Gate {
            release: rx,
            ack: tx,
        };
        ensure!(
            gate.descriptors()[0] >= 3,
            "pool requires open standard descriptors"
        );
        let child = runtime::spawn_gated(image, job, Some(gate))?;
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

    // The pipe writer closes in exec. An explicit X identifies exec failure.
    // Always check the wait status too, since fatal signals can produce EOF.
    fn dispatch(mut self) -> Result<(Duration, Duration, i32)> {
        let start = Instant::now();
        self.release.write_all(b"G")?;
        let mut ack = Vec::new();
        self.ack.read_to_end(&mut ack)?;
        let dispatch = start.elapsed();
        let code = self.child.wait()?;
        ensure!(ack.is_empty() || code != 0, "worker failed to exec");
        Ok((dispatch, start.elapsed(), code))
    }
}

fn options(args: Vec<OsString>) -> Result<(usize, usize, Vec<OsString>)> {
    let mut args = args.into_iter().peekable();
    let mut size = 4usize;
    let mut runs = 1usize;
    while let Some("--size" | "--runs") = args.peek().and_then(|v| v.to_str()) {
        let flag = args.next().unwrap();
        let n = args
            .next()
            .and_then(|v| v.into_string().ok())
            .context("missing pool option value")?
            .parse::<usize>()?;
        if flag == "--size" {
            size = n;
        } else {
            runs = n;
        }
    }
    ensure!((1..=64).contains(&size), "pool size must be 1..=64");
    ensure!((1..=100_000).contains(&runs), "runs must be 1..=100000");
    Ok((size.min(runs), runs, args.collect()))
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
    let (size, runs, args) = options(args)?;
    let (tag, job) = job_from(args)?;
    ensure!(
        job.snapshot.is_none(),
        "snapshot output is unsupported in pool mode"
    );
    let image = registry::resolve(base, &tag)?;
    let mut slots = VecDeque::with_capacity(size);
    for _ in 0..size {
        slots.push_back(Slot::prepare(&image, &job)?);
    }
    for slot in &mut slots {
        slot.ready()?;
    }
    let initial = start.elapsed();
    let mut dispatch = Vec::with_capacity(runs);
    let mut exit = Vec::with_capacity(runs);
    let mut refill = Duration::ZERO;
    let mut stall = Duration::ZERO;
    let mut result = 0;
    let mut failures = 0;
    for i in 0..runs {
        let mut slot = slots.pop_front().context("pool empty")?;
        if !slot.ready {
            let waiting = Instant::now();
            slot.ready()?;
            stall += waiting.elapsed();
        }
        let (exec, completed, code) = slot.dispatch()?;
        if code != 0 {
            if result == 0 {
                result = code;
            }
            failures += 1;
        } else {
            dispatch.push(exec);
            exit.push(completed);
        }
        if i + size < runs {
            let prep = Instant::now();
            slots.push_back(Slot::prepare(&image, &job)?);
            refill += prep.elapsed();
        }
    }
    let total = start.elapsed();
    let summary = json!({
        "runs":runs,"size":size,"successes":runs-failures,"failures":failures,
        "initial_ms":ms(initial),"refill_spawn_ms":ms(refill),"refill_wait_ms":ms(stall),
        "dispatch_to_exec_ms":stats(dispatch),"dispatch_to_exit_ms":stats(exit),
        "wall_ms":ms(total),"wall_ms_per_job":ms(total)/runs as f64,
        "successful_jobs_per_second":(runs-failures) as f64/total.as_secs_f64()
    });
    eprintln!("bolt pool: {summary}");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn option_bounds_and_forwarding() {
        let opts = |s: &str| options(s.split_whitespace().map(OsString::from).collect());
        let (size, runs, rest) = opts("--size 8 --runs 2 tag echo --runs 7").unwrap();
        assert_eq!((size, runs), (2, 2));
        assert_eq!(rest, ["tag", "echo", "--runs", "7"]);
        assert_eq!(opts("tag").unwrap().1, 1);
        for s in [
            "--size 0",
            "--size 65",
            "--runs 0",
            "--runs 100001",
            "--runs",
        ] {
            assert!(opts(s).is_err());
        }
    }
    #[test]
    fn check_distribution() {
        let xs = (1..=20).rev().map(Duration::from_millis).collect();
        assert_eq!(stats(xs), json!({"median":10.5,"p95":19.0}));
        assert_eq!(stats(vec![]), Value::Null);
    }
}
