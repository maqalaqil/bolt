//! Prepare individual offline roots during sustained, costly launches.
//! Workers are never recycled. A warm start still
//! creates a new PID 1 with its own namespaces, stdio, arguments and overlay.
use super::{cleanup, retirement::Retirement, Container};
use crate::{
    pool::Gate,
    runtime::{layer::Discarded, standby::Worker, Capture, Child, Job},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Leave enough time between launches for setup and the kernel's teardown
// work. Allow a second launch after an idle tick but never accumulate credit
// for a large burst. Only matching jobs in a sustained stream are paced.
const STEP: Duration = Duration::from_millis(1);
const IDLE: Duration = Duration::from_millis(40);
const REFRESH: Duration = Duration::from_millis(250);
const BACKOFF: Duration = Duration::from_secs(1);
const PREPARING: usize = 8;
const REAP_INTERVAL: Duration = Duration::from_millis(1);

struct Template {
    image: PathBuf,
    scratch_mb: Option<u32>,
    read_only: bool,
    retained: bool,
}
impl Template {
    fn matches(&self, image: &Path, job: &Job) -> bool {
        self.image == image
            && self.scratch_mb == job.scratch_mb
            && self.read_only == job.read_only
            && self.retained == job.restart_layer.is_some()
    }
}

struct Batch {
    template: Template,
    last: Instant,
    refresh: Instant,
    capacity: usize,
    paced: bool,
    idle: Duration,
    pending: usize,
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
                retained: job.restart_layer.is_some(),
            },
            last: now,
            refresh: now + REFRESH,
            capacity,
            paced: true,
            idle: IDLE,
            pending: 0,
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

    // Budget at most two new workers per matching launch. Build only
    // one per poll turn, after all runnable clients have been served.
    fn schedule(&mut self) {
        self.pending = (self.pending + 2)
            .min(PREPARING.saturating_sub(self.preparing.len()))
            .min(
                self.capacity
                    .saturating_sub(self.ready.len() + self.preparing.len()),
            );
    }

    fn refill<'a>(
        &mut self,
        mut records: impl Iterator<Item = &'a Container>,
    ) -> anyhow::Result<()> {
        if self.pending == 0 {
            return Ok(());
        }
        // Never retain a client command or mount lease for future refills.
        // A successful handoff saves a writable root immediately. That
        // prevents dispatching a restart to a spare, but the image is
        // still valid for preparing unrelated, fresh containers.
        if !records.any(|c| {
            c.started.is_some() && compatible(&c.job) && self.template.matches(&c.image, &c.job)
        }) {
            self.pending = 0;
            return Ok(());
        }
        self.pending -= 1;
        self.preparing.push_back(Worker::prepare(
            &self.template.image,
            self.template.read_only,
            self.template.scratch_mb,
            self.template.retained,
        )?);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Reserve {
    pub(super) disabled: bool,
    batch: Option<Batch>,
    // Until it has ended, a worker can still create its files.
    retired: Vec<(Child, Option<Discarded>)>,
    /// Empty layers of workers that never received a command.
    pub(super) discarded: Vec<Discarded>,
    next_reap: Option<Instant>,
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
            let due = batch.last + batch.idle;
            if due <= now {
                self.clear();
            } else {
                *timeout = (*timeout).min((due - now).as_nanos().div_ceil(1_000_000) as i32);
            }
        }
        if self.batch.as_ref().is_some_and(|b| b.pending != 0) {
            *timeout = 0;
        }
        if let Some(due) = self.next_reap {
            if due <= now {
                // WNOHANG and exact PIDs only. No blocking Drop while a
                // cancelled namespace is still running its kernel teardown.
                // runtime::Child retries EINTR. An ECHILD result means
                // there is no child left for this daemon to collect.
                for (mut child, files) in std::mem::take(&mut self.retired) {
                    if matches!(child.try_wait(), Ok(None)) {
                        self.retired.push((child, files));
                    } else {
                        self.discarded.extend(files);
                    }
                }
                self.next_reap = if self.cleanup.reap() && self.retired.is_empty() {
                    None
                } else {
                    Some(now + REAP_INTERVAL)
                };
            }
            if let Some(next) = self.next_reap {
                *timeout = (*timeout).min(
                    next.saturating_duration_since(now)
                        .as_nanos()
                        .div_ceil(1_000_000) as i32,
                );
            }
        }
        self.clock.tick(now, tickets.map(|t| t.seq).min(), timeout);
    }

    // A millisecond poll rounds a sub-millisecond launch deadline up to
    // a whole tick. Bound the precise wait by the other clients' timers.
    pub(super) fn poll_timeout(&self, timeout: i32) -> Duration {
        let mut wait = Duration::from_millis(timeout as u64);
        if self.clock.front.is_some() {
            let now = Instant::now();
            wait = wait.min(self.clock.due.unwrap_or(now).saturating_duration_since(now));
        }
        wait
    }

    pub(super) fn clear(&mut self) {
        if let Some(mut batch) = self.batch.take() {
            let workers = batch.ready.drain(..).chain(batch.preparing.drain(..));
            for (child, files) in workers.map(Worker::retire) {
                self.retired.push((child, files));
            }
            self.cleanup.idle();
            self.next_reap = Some(Instant::now());
        }
        self.clock.due = None;
    }

    /// Wait for all workers at the end of the server.
    pub(super) fn finish(&mut self) {
        self.clear();
        for (child, files) in self.retired.drain(..) {
            drop(child);
            self.discarded.extend(files);
        }
    }

    pub(super) fn refill<'a>(&mut self, records: impl Iterator<Item = &'a Container>) {
        if let Some(batch) = &mut self.batch {
            if batch.refill(records).is_err() {
                self.pause();
            }
        }
    }

    pub(super) fn pause(&mut self) {
        self.clear();
        self.retry = Some(Instant::now() + BACKOFF);
    }

    // Only after removal. Leave disk roots and their scratch leases
    // together and let the normal drop order handle them.
    pub(super) fn release_layer(&self, job: &mut Job) {
        if self.active() && compatible(job) {
            if let Some(root) = job
                .restart_layer
                .as_mut()
                .and_then(|l| l.take_memory_root())
            {
                self.cleanup.release(root);
            }
        }
    }

    pub(super) fn active(&self) -> bool {
        self.batch.is_some()
    }

    pub(super) fn delay(&mut self, c: &Container, id: &str, now: Instant) -> Option<Ticket> {
        let b = self.batch.as_ref()?;
        if !b.paced
            || c.child.is_some()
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
        // Never accumulate cancelled batches or count their slots twice.
        if self.next_reap.is_some() || self.retry.is_some_and(|t| t > now) {
            return None;
        }
        if self.batch.is_none() {
            let capacity = retirement.refresh_standby_budget().min(cap);
            if capacity == 0 {
                self.pause();
                return None;
            }
            let mut batch = Batch::new(image, job, capacity, now);
            // Only kernels with expensive fallback tunnel deletion need
            // admission pacing. A loopback reserve must never queue a start.
            batch.paced = !retirement.loopback_only();
            self.batch = Some(batch);
        }
        let batch = self.batch.as_mut()?;
        if !batch.template.matches(image, job) {
            return None;
        }
        batch.idle = if retirement.intermittent() {
            super::retirement::LOOPBACK_IDLE
        } else {
            IDLE
        };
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
        // Commit the handoff before scheduling replenishment. A later
        // preparation failure must never retry an assigned command.
        let launched = if let Some(spare) = spare {
            let pin = self.cleanup.pin(spare.pid());
            match spare.dispatch(image, job, capture, gate) {
                Ok(child) => Some((child, pin)),
                Err(spare) => {
                    // No descriptor handoff succeeded, so a retry is safe.
                    self.pause();
                    self.retired.push(spare.retire());
                    self.next_reap = Some(now);
                    return None;
                }
            }
        } else {
            None
        };
        batch.schedule();
        launched
    }
}

/// A worker brings an empty layer. It cannot open a container's own files.
pub(super) fn eligible(job: &Job) -> bool {
    compatible(job) && !job.restart_layer.as_ref().is_some_and(|l| l.used())
}

fn compatible(job: &Job) -> bool {
    job.user.is_root()
        && job.groups.is_empty()
        && job.privileges.is_default()
        && !job.network.enabled()
        && *job.network.dns() == Default::default()
        && job.mounts.is_empty()
        && job.snapshot.is_none()
        && !job.init
        && !job.trace
        && job.limits.is_empty()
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
    fn refills_are_bounded_cancelled_and_never_wait_for_a_request() -> anyhow::Result<()> {
        use crate::runtime::standby::tests::fixture;
        let (worker, _peer, job) = fixture()?;
        let now = Instant::now();
        let mut batch = Batch::new(Path::new("image"), &job, 32, now);
        batch.preparing.push_back(worker);
        batch.schedule();
        assert_eq!(batch.pending, 2);
        for _ in 0..32 {
            batch.schedule();
        }
        assert_eq!(batch.pending, PREPARING - 1);
        batch.capacity = 2;
        batch.schedule();
        assert_eq!(batch.pending, 1);
        let mut reserve = Reserve {
            batch: Some(batch),
            ..Reserve::default()
        };
        let mut timeout = 500;
        reserve.tick(now, std::iter::empty(), &mut timeout);
        assert_eq!(timeout, 0);
        // Auto-removal may remove the last compatible record before refill.
        reserve.refill(std::iter::empty());
        assert_eq!(reserve.batch.as_ref().unwrap().pending, 0);
        let mut timeout = 500;
        reserve.tick(now, std::iter::empty(), &mut timeout);
        assert_eq!(timeout, IDLE.as_millis() as i32);
        reserve.tick(now + IDLE, std::iter::empty(), &mut timeout);
        assert!(!reserve.active());
        Ok(())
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
        let mut reserve = Reserve {
            batch: Some(batch),
            ..Reserve::default()
        };
        reserve.clear();
        assert!(!reserve.active());
        assert_eq!(reserve.retired.len(), 2);
        let due = reserve.next_reap.expect("scheduled reap");
        reserve.tick(due, std::iter::empty(), &mut 500);
        assert!(reserve.retired.is_empty() && reserve.next_reap.is_none());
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
        state.standby.batch.as_mut().unwrap().paced = false;
        assert!(state.standby.delay(c, id, now).is_none());
        assert!(state.standby.clock.front.is_none());
        state.standby.batch.as_mut().unwrap().paced = true;
        let queue = |state: &mut State| -> anyhow::Result<_> {
            let (local, mut peer) = UnixStream::pair()?;
            let mut client = Client::new(local)?;
            peer.write_all(
                b"POST /v1.44/containers/chosen/start HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
            )?;
            assert!(client.advance(&base, state, libc::POLLIN, 0)?);
            assert_eq!(client.ticket.as_ref().unwrap().id, id);
            Ok((client, peer))
        };
        let (mut stale, mut old_peer) = queue(&mut state)?;
        let (mut client, mut peer) = queue(&mut state)?;
        // A third client wins the race. Simulate its completed launch
        // without cloning or running a payload inside the test process.
        let (worker, _channel, _) = crate::runtime::standby::tests::fixture()?;
        let c = state.jobs.get_mut(id).unwrap();
        c.child = Some(worker.retire().0);
        c.started = Some(std::time::SystemTime::now());
        c.exit.set(Some(0));
        state.standby.clock.due = None;
        state.standby.tick(
            Instant::now(),
            stale.ticket.iter().chain(client.ticket.iter()),
            &mut 500,
        );
        assert!(stale.advance(&base, &mut state, 0, 0)?);
        let mut reply = [0; 512];
        old_peer.set_nonblocking(true)?;
        let count = old_peer.read(&mut reply)?;
        let reply = std::str::from_utf8(&reply[..count])?;
        assert!(
            reply.starts_with("HTTP/1.1 409") && reply.contains("already started while queued")
        );
        assert_eq!(state.jobs[id].exit.get(), Some(0));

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
