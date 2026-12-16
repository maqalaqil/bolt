//! Resource usage in Docker's format. Containers with a cgroup report its
//! counters. For others the same numbers come from /proc, so that they need
//! no cgroup before anyone asks.
use super::{boolean, monitor::timestamp, query_args, Container, Exit, Http, Pending, Reply};
use crate::limits::{tree, Stat};
use anyhow::{ensure, Result};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

/// The client divides two samples to get a CPU percentage. A single answer
/// needs both, and this is long enough for a stable result.
const SAMPLE: Duration = Duration::from_millis(100);
const INTERVAL: Duration = Duration::from_secs(1);

/// Where to read one container's usage, without access to its record.
struct Source {
    id: String,
    name: String,
    pid: libc::pid_t,
    commands: Vec<libc::pid_t>,
    group: Option<PathBuf>,
    memory: Option<u64>,
    pids: Option<u64>,
}

#[derive(Default)]
struct Usage {
    cpu: u64,
    user: u64,
    system: u64,
    /// Periods, throttled periods and throttled nanoseconds.
    throttling: [u64; 3],
    memory: u64,
    details: Map<String, Value>,
    tasks: u64,
    blocks: Vec<Value>,
}

/// Names and values of a flat keyed cgroup file.
fn keyed(text: &str) -> HashMap<&str, u64> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ')?;
            Some((key, value.parse().ok()?))
        })
        .collect()
}

fn sysconf(name: libc::c_int) -> u64 {
    // SAFETY: sysconf takes a constant and has no memory effects.
    u64::try_from(unsafe { libc::sysconf(name) }).unwrap_or(1)
}

/// CPU time of a process in nanoseconds. /proc only counts clock ticks.
fn precise(pid: libc::pid_t) -> Option<u64> {
    let mut clock = 0;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: both calls receive writable storage for their results.
    let ok = unsafe {
        libc::clock_getcpuclockid(pid, &mut clock) == 0
            && libc::clock_gettime(clock, &mut time) == 0
    };
    ok.then(|| time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64)
}

fn private_memory(pid: libc::pid_t) -> Option<[u64; 2]> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| {
        let line = status.lines().find_map(|l| l.strip_prefix(name))?;
        let kib: u64 = line.trim().strip_suffix(" kB")?.parse().ok()?;
        Some(kib * 1024)
    };
    Some([field("RssAnon:")?, field("RssFile:")?])
}

impl Source {
    fn measure(&self) -> Usage {
        match &self.group {
            Some(group) => Self::cgroup(group),
            None => self.processes(),
        }
    }

    fn cgroup(group: &std::path::Path) -> Usage {
        let read = |file: &str| fs::read_to_string(group.join(file)).unwrap_or_default();
        let number = |file: &str| read(file).trim().parse().unwrap_or(0);
        let cpu = read("cpu.stat");
        let cpu = keyed(&cpu);
        let time = |key: &str| cpu.get(key).map_or(0, |us| us * 1000);
        let memory = read("memory.stat");
        let mut blocks = Vec::new();
        for line in read("io.stat").lines() {
            let mut words = line.split_ascii_whitespace();
            let device = words.next().and_then(|d| d.split_once(':'));
            let Some((Ok(major), Ok(minor))) =
                device.map(|(a, b)| (a.parse::<u64>(), b.parse::<u64>()))
            else {
                continue;
            };
            for word in words {
                let (op, value) = match word.split_once('=') {
                    Some(("rbytes", value)) => ("read", value),
                    Some(("wbytes", value)) => ("write", value),
                    _ => continue,
                };
                let value: u64 = value.parse().unwrap_or(0);
                blocks.push(json!({"major":major,"minor":minor,"op":op,"value":value}));
            }
        }
        Usage {
            cpu: time("usage_usec"),
            user: time("user_usec"),
            system: time("system_usec"),
            throttling: [
                cpu.get("nr_periods").copied().unwrap_or(0),
                cpu.get("nr_throttled").copied().unwrap_or(0),
                time("throttled_usec"),
            ],
            memory: number("memory.current"),
            details: keyed(&memory)
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.into()))
                .collect(),
            tasks: number("pids.current"),
            blocks,
        }
    }

    fn processes(&self) -> Usage {
        let tick = 1_000_000_000 / sysconf(libc::_SC_CLK_TCK).max(1);
        let mut usage = Usage::default();
        let mut file = 0;
        let mut roots = vec![self.pid];
        roots.extend(&self.commands);
        for pid in tree(&roots).unwrap_or_default() {
            let Some(stat) = Stat::read(pid) else {
                continue;
            };
            // A parent counts the children that it has waited for.
            let [user, system] = stat.children;
            usage.user += (stat.user + user) * tick;
            usage.system += (stat.system + system) * tick;
            let own = precise(pid).unwrap_or((stat.user + stat.system) * tick);
            usage.cpu += own + (user + system) * tick;
            usage.tasks += stat.threads;
            if let Some([anonymous, mapped]) = private_memory(pid) {
                usage.memory += anonymous;
                file += mapped;
            }
        }
        usage.details.insert("anon".into(), usage.memory.into());
        usage.details.insert("file_mapped".into(), file.into());
        usage.details.insert("inactive_file".into(), 0.into());
        usage
    }

    fn networks(&self) -> Map<String, Value> {
        let text = fs::read_to_string(format!("/proc/{}/net/dev", self.pid)).unwrap_or_default();
        text.lines().filter_map(interface).collect()
    }
}

/// One line of /proc/net/dev. Docker leaves out the loopback device.
fn interface(line: &str) -> Option<(String, Value)> {
    let (name, counters) = line.split_once(':')?;
    let name = name.trim();
    let n: Vec<u64> = counters
        .split_ascii_whitespace()
        .map_while(|value| value.parse().ok())
        .collect();
    (name != "lo" && n.len() >= 12).then(|| {
        let value = json!({
            "rx_bytes":n[0], "rx_packets":n[1], "rx_errors":n[2], "rx_dropped":n[3],
            "tx_bytes":n[8], "tx_packets":n[9], "tx_errors":n[10], "tx_dropped":n[11]
        });
        (name.to_owned(), value)
    })
}

fn total_memory() -> u64 {
    sysconf(libc::_SC_PHYS_PAGES) * sysconf(libc::_SC_PAGESIZE)
}

/// Time that all CPUs together could have worked since the host started.
fn host_time(cpus: u64) -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a constant clock and writable storage.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    (now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64) * cpus
}

/// Docker reports a stopped container with empty counters.
fn empty(id: &str, name: &str) -> Value {
    let never = timestamp(None);
    let cpu = json!({"cpu_usage":{"total_usage":0,"usage_in_kernelmode":0,"usage_in_usermode":0},
        "throttling_data":{"periods":0,"throttled_periods":0,"throttled_time":0}});
    json!({"id":id, "name":name, "read":never, "preread":never, "pids_stats":{},
        "blkio_stats":{"io_service_bytes_recursive":null}, "num_procs":0, "storage_stats":{},
        "cpu_stats":cpu, "precpu_stats":cpu, "memory_stats":{}})
}

pub(super) struct Stream {
    source: Source,
    exit: Exit,
    /// The CPU part of the last sample and its time.
    last: Option<(Value, SystemTime)>,
    next: Instant,
    once: bool,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Stream({})", self.source.id)
    }
}

impl Stream {
    fn sample(&mut self) -> Value {
        let source = &self.source;
        let usage = source.measure();
        let at = SystemTime::now();
        let cpus = sysconf(libc::_SC_NPROCESSORS_ONLN);
        let [periods, throttled, time] = usage.throttling;
        let cpu = json!({
            "cpu_usage":{"total_usage":usage.cpu, "usage_in_kernelmode":usage.system,
                "usage_in_usermode":usage.user},
            "system_cpu_usage":host_time(cpus), "online_cpus":cpus,
            "throttling_data":{"periods":periods,"throttled_periods":throttled,"throttled_time":time}
        });
        let mut value = empty(&source.id, &source.name);
        if let Some((before, time)) = self.last.replace((cpu.clone(), at)) {
            value["precpu_stats"] = before;
            value["preread"] = timestamp(Some(time)).into();
        }
        value["read"] = timestamp(Some(at)).into();
        value["cpu_stats"] = cpu;
        value["pids_stats"] = json!({"current":usage.tasks});
        if let Some(limit) = source.pids {
            value["pids_stats"]["limit"] = limit.into();
        }
        value["memory_stats"] = json!({
            "usage":usage.memory, "stats":usage.details,
            "limit":source.memory.unwrap_or_else(total_memory)
        });
        if !usage.blocks.is_empty() {
            value["blkio_stats"]["io_service_bytes_recursive"] = usage.blocks.into();
        }
        let networks = source.networks();
        if !networks.is_empty() {
            value["networks"] = networks.into();
        }
        value
    }

    pub(super) fn wake(&self, timeout: &mut i32) {
        if self.exit.get().is_some() {
            *timeout = 0;
            return;
        }
        let remaining = self.next.saturating_duration_since(Instant::now());
        *timeout = (*timeout).min(remaining.as_nanos().div_ceil(1_000_000) as i32);
    }

    /// A single answer, once its second sample is due.
    pub(super) fn single(&mut self) -> Option<Reply> {
        if self.exit.get().is_some() {
            return Some(Http(200, empty(&self.source.id, &self.source.name)));
        }
        (Instant::now() >= self.next).then(|| Http(200, self.sample()))
    }

    /// Append one chunk when it is due. The stream ends with the container.
    pub(super) fn advance(&mut self, out: &mut Vec<u8>) -> io::Result<bool> {
        if self.exit.get().is_some() {
            out.extend_from_slice(b"0\r\n\r\n");
            return Ok(false);
        }
        let now = Instant::now();
        if now >= self.next {
            self.next = now + INTERVAL;
            let mut data = self.sample().to_string();
            data.push('\n');
            write!(out, "{:x}\r\n{data}\r\n", data.len())?;
        }
        Ok(true)
    }

    pub(super) fn once(&self) -> bool {
        self.once
    }
}

impl Container {
    pub(super) fn stats(&self, id: &str, query: &str, commands: Vec<libc::pid_t>) -> Result<Reply> {
        let mut args = query_args(query)?;
        let follow = args
            .remove("stream")
            .map_or(Ok(true), |v| boolean(Some(v)))?;
        let immediate = boolean(args.remove("one-shot"))?;
        ensure!(args.is_empty(), "unsupported stats query");
        ensure!(!(follow && immediate), "one-shot requires stream=false");
        let name = self.name(id);
        let Some(child) = self.child.as_ref().filter(|_| self.running()) else {
            return Ok(Http(200, empty(id, &name)));
        };
        let mut stream = Stream {
            source: Source {
                id: id.to_owned(),
                name,
                pid: child.pid(),
                commands,
                group: child.group().map(|g| g.path().to_owned()),
                memory: self.job.limits.memory,
                pids: self.job.limits.pids,
            },
            exit: self.exit.clone(),
            last: None,
            next: Instant::now(),
            once: !follow,
        };
        if immediate {
            return Ok(Http(200, stream.sample()));
        }
        if !follow {
            stream.sample();
            stream.next += SAMPLE;
        }
        Ok(Reply::Wait(Pending::Stats(Box::new(stream))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Source {
        Source {
            id: "id".into(),
            name: "/name".into(),
            pid: std::process::id() as libc::pid_t,
            commands: vec![],
            group: None,
            memory: None,
            pids: None,
        }
    }

    #[test]
    fn processes_have_usage_without_a_cgroup() {
        let before = source().processes();
        let deadline = Instant::now() + Duration::from_millis(30);
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let after = source().processes();
        assert!(
            after.cpu >= before.cpu + 20_000_000,
            "{} {}",
            before.cpu,
            after.cpu
        );
        assert!(after.memory > 0 && after.tasks > 0);
    }

    #[test]
    fn samples_have_the_fields_that_clients_divide() {
        let mut stream = Stream {
            source: source(),
            exit: Exit::default(),
            last: None,
            next: Instant::now(),
            once: false,
        };
        let mut out = Vec::new();
        assert!(stream.advance(&mut out).unwrap());
        assert!(!out.is_empty());
        out.clear();
        // Nothing is due for another second.
        assert!(stream.advance(&mut out).unwrap() && out.is_empty());
        let value = stream.sample();
        let total = |part: &str| value[part]["system_cpu_usage"].as_u64().unwrap();
        assert!(total("cpu_stats") > total("precpu_stats"));
        assert!(value["memory_stats"]["limit"].as_u64().unwrap() > 1 << 20);
        stream.exit.set(Some(0));
        assert!(!stream.advance(&mut out).unwrap());
        assert_eq!(out, b"0\r\n\r\n");
    }

    #[test]
    fn network_counters_skip_loopback_and_headers() {
        let line = "  eth0: 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16";
        let (name, value) = interface(line).unwrap();
        assert_eq!((name.as_str(), &value["tx_bytes"]), ("eth0", &json!(9)));
        assert!(interface(&line.replace("eth0", "lo")).is_none());
        assert!(interface(" face |bytes    packets errs").is_none());
    }
}
