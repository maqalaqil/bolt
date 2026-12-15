//! Prepare individual offline roots only after a sustained run on a kernel
//! with fallback tunnels. Workers are never recycled. A warm start still
//! creates a new PID 1 with its own namespaces, stdio, arguments and overlay.
use super::{cleanup, retirement::Retirement, Container};
use crate::{
    pool::Gate,
    runtime::{standby::Worker, Capture, Child, Job},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Leave enough time between launches for setup and the kernel's teardown
// work. Allow a second launch after an idle tick but never accumulate credit
// for a large burst. Only matching jobs in a sustained stream are paced.
pub(super) const STEP: Duration = Duration::from_micros(760);
const IDLE: Duration = Duration::from_millis(40);
const REFRESH: Duration = Duration::from_millis(250);
const BACKOFF: Duration = Duration::from_secs(1);
const PREPARING: usize = 8;

struct Template {
    image: PathBuf,
    scratch_mb: u32,
    read_only: bool,
}
impl Template {
    fn matches(&self, image: &Path, job: &Job) -> bool {
        self.image == image && self.scratch_mb == job.scratch_mb && self.read_only == job.read_only
    }
}

struct Batch {
    template: Template,
    last: Instant,
    refresh: Instant,
    capacity: usize,
    ready: VecDeque<Worker>,
    preparing: VecDeque<Worker>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        // Start every unused worker's teardown before waiting on any one
        // namespace. Dropping the queues then reaps all owned children.
        for worker in self.ready.iter().chain(&self.preparing) {
            worker.cancel();
        }
    }
}

impl Batch {
    fn new(image: &Path, job: &Job, capacity: usize, now: Instant) -> Self {
        Self {
            template: Template {
                image: image.to_owned(),
                scratch_mb: job.scratch_mb,
                read_only: job.read_only,
            },
            last: now,
            refresh: now + REFRESH,
            capacity,
            ready: VecDeque::new(),
            preparing: VecDeque::new(),
        }
    }
    fn take(&mut self) -> std::io::Result<Option<Worker>> {
        // Preparation can finish out of order. Check each pending socket
        // once so a slow namespace cannot hide later ready workers.
        for _ in 0..self.preparing.len() {
            let mut worker = self.preparing.pop_front().unwrap();
            if worker.ready()? {
                self.ready.push_back(worker);
            } else {
                self.preparing.push_back(worker);
            }
        }
        Ok(self.ready.pop_front())
    }

    fn fill(&mut self, image: &Path, job: &Job) -> anyhow::Result<()> {
        // Grow by at most one extra worker per launch. Never loop waiting
        // for preparation on the thread handling wait, stop and log readers.
        for _ in 0..2 {
            if self.preparing.len() >= PREPARING
                || self.ready.len() + self.preparing.len() >= self.capacity
            {
                break;
            }
            self.preparing.push_back(Worker::prepare(image, job)?);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Reserve {
    pub(super) disabled: bool,
    batch: Option<Batch>,
    retry: Option<Instant>,
    cleanup: cleanup::Cleanup,
    clock: Clock,
}

// One ticket per caller. The complete request remains in that client's
// bounded input buffer. Preserve the resolved job ID across rename/removal.
pub(super) struct Ticket {
    seq: u64,
    pub(super) id: String,
}

#[derive(Default)]
struct Clock {
    serial: u64,
    front: Option<u64>,
    due: Option<Instant>,
}

impl Clock {
    fn tick(&mut self, now: Instant, head: Option<u64>, timeout: &mut i32) {
        self.front = head;
        if head.is_some() {
            let left = self.due.unwrap_or(now).saturating_duration_since(now);
            *timeout = (*timeout).min(left.as_nanos().div_ceil(1_000_000) as i32);
        }
    }
    fn admit(&mut self, now: Instant, seq: Option<u64>) -> bool {
        if self.front != seq || self.due.is_some_and(|d| d > now) {
            return false;
        }
        if seq.is_some() {
            // Recompute the next ticket on the next poll turn. A new
            // client cannot jump ahead while we advance the other clients.
            self.front = Some(0);
        }
        let credit = self
            .due
            .map_or(STEP, |d| now.saturating_duration_since(d).min(STEP));
        self.due = Some(now + STEP - credit);
        true
    }
}

impl Reserve {
    pub(super) fn tick<'a>(
        &mut self,
        now: Instant,
        tickets: impl Iterator<Item = &'a Ticket>,
        timeout: &mut i32,
    ) {
        if let Some(batch) = &self.batch {
            let due = batch.last + IDLE;
            if due <= now {
                self.clear();
            } else {
                *timeout = (*timeout).min((due - now).as_nanos().div_ceil(1_000_000) as i32);
            }
        }
        self.clock.tick(now, tickets.map(|t| t.seq).min(), timeout);
    }

    // A millisecond poll rounds a sub-millisecond launch deadline up to
    // a whole tick. Bound the precise wait by the other clients' timers.
    pub(super) fn poll_timeout(&self, timeout: i32) -> libc::timespec {
        let mut wait = Duration::from_millis(timeout as u64);
        if self.clock.front.is_some() {
            let now = Instant::now();
            wait = wait.min(self.clock.due.unwrap_or(now).saturating_duration_since(now));
        }
        libc::timespec {
            tv_sec: wait.as_secs() as _,
            tv_nsec: wait.subsec_nanos() as _,
        }
    }

    fn clear(&mut self) {
        self.batch = None;
        self.cleanup.idle();
        self.clock.due = None;
    }

    pub(super) fn pause(&mut self) {
        self.clear();
        self.retry = Some(Instant::now() + BACKOFF);
    }

    pub(super) fn active(&self) -> bool {
        self.batch.is_some()
    }

    pub(super) fn delay(&mut self, c: &Container, id: &str, now: Instant) -> Option<Ticket> {
        let b = self.batch.as_ref()?;
        if c.child.is_some()
            || c.options.stdio.open
            || c.options.stdio.terminal.is_some()
            || !b.template.matches(&c.image, &c.job)
            || !eligible(&c.job)
            || self.clock.admit(now, None)
        {
            return None;
        }
        self.clock.serial += 1;
        let seq = self.clock.serial;
        self.clock.front.get_or_insert(seq);
        Some(Ticket {
            seq,
            id: id.to_owned(),
        })
    }

    pub(super) fn release(&mut self, ticket: &Ticket, now: Instant) -> bool {
        self.clock.admit(now, Some(ticket.seq))
    }

    pub(super) fn start(
        &mut self,
        retirement: &Retirement,
        image: &Path,
        job: &Job,
        capture: &Capture,
        gate: &Gate,
    ) -> Option<(Child, Option<cleanup::Pin>)> {
        if self.disabled
            || capture.tty
            || capture.stdin.is_some()
            || gate.immediate_ack().is_none()
            || !eligible(job)
        {
            return None;
        }
        let now = Instant::now();
        let cap = retirement.standby_capacity(now);
        if cap == 0 {
            if self.active() {
                self.clear();
            }
            return None;
        }
        if self.retry.is_some_and(|t| t > now) {
            return None;
        }
        if self.batch.is_none() {
            let capacity = retirement.refresh_standby_budget().min(cap);
            if capacity == 0 {
                self.pause();
                return None;
            }
            self.batch = Some(Batch::new(image, job, capacity, now));
        }
        let batch = self.batch.as_mut()?;
        if !batch.template.matches(image, job) {
            return None;
        }
        batch.last = now;
        if now >= batch.refresh {
            let capacity = retirement.refresh_standby_budget().min(cap);
            if capacity < batch.ready.len() + batch.preparing.len() || capacity == 0 {
                self.pause();
                return None;
            }
            batch.capacity = capacity;
            batch.refresh = now + REFRESH;
        }
        let spare = match batch.take() {
            Ok(w) => w,
            Err(_) => {
                self.pause();
                return None;
            }
        };
        // Let a ready PID 1 begin executing while we create its replacement.
        // After the descriptor handoff, even a failed refill must return the
        // committed child: falling back to another launch would run it twice.
        let launched = if let Some(spare) = spare {
            let pin = self.cleanup.pin(spare.pid());
            match spare.dispatch(image, job, capture, gate) {
                Ok(child) => Some((child, pin)),
                Err(_) => {
                    // No descriptor handoff succeeded, so a retry is safe.
                    self.pause();
                    return None;
                }
            }
        } else {
            None
        };
        if batch.fill(image, job).is_err() {
            self.pause();
        }
        launched
    }
}

pub(super) fn eligible(job: &Job) -> bool {
    !job.network.enabled()
        && job.mounts.is_empty()
        && job.snapshot.is_none()
        && !job.trace
        && job.limits.memory_mb.is_none()
        && job.limits.pids.is_none()
        && job.limits.cpus.is_none()
}

pub(super) fn pressure(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(
            libc::EMFILE | libc::ENFILE | libc::ENOSPC | libc::EUSERS | libc::ENOMEM | libc::EAGAIN
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launch_credit_is_bounded_and_oldest_ticket_goes_first() {
        let mut clock = Clock::default();
        let now = Instant::now();
        assert!(clock.admit(now, None));
        assert!(clock.admit(now, None));
        assert!(!clock.admit(now, None));
        let mut timeout = 500;
        clock.tick(now, Some(2), &mut timeout);
        assert_eq!(timeout, 1);
        assert!(!clock.admit(now + STEP, None));
        assert!(!clock.admit(now + STEP, Some(3)));
        assert!(clock.admit(now + STEP, Some(2)));
        let next = now + Duration::from_secs(1);
        clock.tick(next, Some(3), &mut timeout);
        assert_eq!(timeout, 0);
        assert!(clock.admit(next, Some(3)));
        clock.tick(next, None, &mut timeout);
        assert!(clock.admit(next, None));
        assert!(!clock.admit(next, None));
    }

    #[test]
    fn a_ready_worker_can_pass_a_slow_predecessor() -> anyhow::Result<()> {
        use crate::runtime::standby::tests::fixture;
        use std::io::Write;

        let (first, mut slow, job) = fixture()?;
        let (second, mut fast, _) = fixture()?;
        let mut batch = Batch::new(Path::new("image"), &job, 8, Instant::now());
        batch.preparing.extend([first, second]);
        assert!(batch.take()?.is_none());
        fast.write_all(b"R")?;
        assert!(batch.take()?.is_some());
        assert_eq!(batch.preparing.len(), 1);
        assert!(batch.take()?.is_none());
        slow.write_all(b"R")?;
        assert!(batch.take()?.is_some());
        assert!(batch.preparing.is_empty());
        assert!(batch.take()?.is_none());
        Ok(())
    }

    #[test]
    fn discarding_a_batch_only_closes_unassigned_workers() -> anyhow::Result<()> {
        use crate::runtime::standby::tests::fixture;
        use std::io::{Read, Write};

        let (selected, mut caller, job) = fixture()?;
        let (unused, mut ready, _) = fixture()?;
        let (starting, mut pending, _) = fixture()?;
        let mut batch = Batch::new(Path::new("image"), &job, 8, Instant::now());
        batch.preparing.extend([selected, unused, starting]);
        caller.write_all(b"R")?;
        ready.write_all(b"R")?;
        let selected = batch.take()?.unwrap();
        assert_eq!((batch.ready.len(), batch.preparing.len()), (1, 1));
        drop(batch);
        for peer in [&mut ready, &mut pending] {
            peer.set_nonblocking(true)?;
            assert_eq!(peer.read(&mut [0])?, 0);
        }
        caller.set_nonblocking(true)?;
        assert_eq!(
            caller.read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(selected);
        assert_eq!(caller.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn queued_start_cannot_follow_a_reassigned_name() -> anyhow::Result<()> {
        use crate::api::{Client, Http, State};
        use std::{
            fs,
            io::{Read, Write},
            os::unix::net::UnixStream,
        };
        let base = std::env::temp_dir().join(format!("bolt-queued-start-{}", std::process::id()));
        let digest = "d".repeat(64);
        fs::create_dir_all(base.join("images").join(&digest))?;
        fs::create_dir(base.join("tags"))?;
        fs::write(base.join("tags/demo"), digest)?;
        let mut state = State::default();
        let create = "/containers/create?name=chosen";
        let job = br#"{"Image":"demo","Cmd":["true"],"HostConfig":{"NetworkMode":"none"}}"#;
        let Http(201, created) = state.dispatch(&base, "POST", create, job)? else {
            panic!("expected a new record");
        };
        let id = created["Id"].as_str().unwrap();
        let c = &state.jobs[id];
        let now = Instant::now();
        state.standby.batch = Some(Batch::new(&c.image, &c.job, 8, now));
        state.standby.clock.due = Some(now + Duration::from_secs(30));
        let (local, mut peer) = UnixStream::pair()?;
        let mut client = Client::new(local)?;
        peer.write_all(
            b"POST /v1.44/containers/chosen/start HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
        )?;
        assert!(client.advance(&base, &mut state, libc::POLLIN, 0)?);
        assert_eq!(client.ticket.as_ref().unwrap().id, id);
        assert!(matches!(
            state.dispatch(&base, "DELETE", "/containers/chosen", &[])?,
            Http(204, _)
        ));
        let Http(201, replacement) = state.dispatch(&base, "POST", create, job)? else {
            panic!("expected a replacement record");
        };
        fs::remove_dir_all(&base)?;
        state.standby.clock.due = None;
        state
            .standby
            .tick(Instant::now(), client.ticket.iter(), &mut 500);
        assert!(client.advance(&base, &mut state, 0, 0)?);
        assert!(client.ticket.is_none());
        let mut status = [0; 12];
        peer.set_nonblocking(true)?;
        peer.read_exact(&mut status)?;
        assert_eq!(&status, b"HTTP/1.1 404");
        assert!(state.jobs[replacement["Id"].as_str().unwrap()]
            .child
            .is_none());
        Ok(())
    }
}
