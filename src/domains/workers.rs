//! Threads that serve one connection after another. Starting a thread for
//! every connection cost more than a request on loopback.
use std::{
    io,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread,
    time::Duration,
};

const STACK: usize = 512 * 1024;
/// A thread without work for this long ends.
const IDLE: Duration = Duration::from_secs(30);

type Job = Box<dyn FnOnce() + Send>;
type Idle = Mutex<Vec<(u64, mpsc::Sender<Job>)>>;

#[derive(Default)]
pub(super) struct Workers {
    idle: Arc<Idle>,
    next: AtomicU64,
}

fn lock(idle: &Idle) -> MutexGuard<'_, Vec<(u64, mpsc::Sender<Job>)>> {
    idle.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Workers {
    /// Run the job on a waiting thread, or on a new one.
    pub(super) fn run(&self, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let mut job: Job = Box::new(job);
        loop {
            let Some((_, worker)) = lock(&self.idle).pop() else {
                break;
            };
            match worker.send(job) {
                Ok(()) => return Ok(()),
                // That thread has ended.
                Err(mpsc::SendError(back)) => job = back,
            }
        }
        let idle = self.idle.clone();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || work(id, job, &idle))
            .map(drop)
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        lock(&self.idle).len()
    }
}

fn work(id: u64, mut job: Job, idle: &Idle) {
    let (sender, jobs) = mpsc::channel();
    loop {
        job();
        lock(idle).push((id, sender.clone()));
        job = match jobs.recv_timeout(IDLE) {
            Ok(next) => next,
            Err(_) => {
                let mut list = lock(idle);
                if let Some(at) = list.iter().position(|(other, _)| *other == id) {
                    list.swap_remove(at);
                    return;
                }
                drop(list);
                // Someone took this thread from the list just now: its job is
                // on the way.
                match jobs.recv() {
                    Ok(next) => next,
                    Err(_) => return,
                }
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_serves_one_job_after_another() {
        let workers = Workers::default();
        let (done, finished) = mpsc::channel();
        for _ in 0..3 {
            let done = done.clone();
            workers
                .run(move || done.send(thread::current().id()).unwrap())
                .unwrap();
            let id = finished.recv().unwrap();
            // The thread puts itself back on the list after its job.
            while workers.waiting() == 0 {
                thread::yield_now();
            }
            assert_eq!(workers.waiting(), 1, "{id:?}");
        }
    }

    #[test]
    fn busy_threads_get_company() {
        let workers = Workers::default();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let (started, running) = mpsc::channel();
        for _ in 0..4 {
            let (gate, started) = (gate.clone(), started.clone());
            workers
                .run(move || {
                    started.send(()).unwrap();
                    gate.lock().unwrap().recv().unwrap();
                })
                .unwrap();
        }
        // Four jobs that wait at the same time need four threads.
        for _ in 0..4 {
            running.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        for _ in 0..4 {
            release.send(()).unwrap();
        }
    }
}
