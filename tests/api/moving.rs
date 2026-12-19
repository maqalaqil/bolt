//! Containers get a cgroup of their own when they start. If they started
//! before the host offered one, their first pause or update moves them.
use super::{limits::session, *};
use std::path::Path;

/// Parent and state of every process on the host.
fn processes() -> Vec<(i32, i32, String)> {
    let entries = fs::read_dir("/proc").unwrap().flatten();
    let stat = |entry: fs::DirEntry| {
        let pid = entry.file_name().to_str()?.parse().ok()?;
        let text = fs::read_to_string(entry.path().join("stat")).ok()?;
        let mut fields = text.rsplit_once(')')?.1.split_ascii_whitespace();
        let state = fields.next()?.to_owned();
        Some((pid, fields.next()?.parse().ok()?, state))
    };
    entries.filter_map(stat).collect()
}

/// The living descendants of a process, and itself.
fn family(root: i32) -> Vec<i32> {
    let all = processes();
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&pid) = found.get(next) {
        found.extend(all.iter().filter(|p| p.1 == pid).map(|p| p.0));
        next += 1;
    }
    let alive = |pid: &i32| all.iter().any(|p| p.0 == *pid && p.2 != "Z");
    found.into_iter().filter(alive).collect()
}

fn cgroup(pid: i32) -> Option<PathBuf> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = text.lines().find_map(|line| line.strip_prefix("0::/"))?;
    Some(Path::new("/sys/fs/cgroup").join(path))
}

/// A directory for XDG_RUNTIME_DIR without a systemd socket, until `arrive`.
struct Session(PathBuf);

impl Session {
    fn absent(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-session-{name}-{}", std::process::id()));
        fs::create_dir_all(path.join("systemd")).unwrap();
        Self(path)
    }

    /// The server asks again when a request needs a cgroup.
    fn arrive(&self) {
        // SAFETY: geteuid has no failure mode.
        let uid = unsafe { libc::geteuid() };
        let real = env::var_os("XDG_RUNTIME_DIR")
            .map_or_else(|| format!("/run/user/{uid}").into(), PathBuf::from);
        std::os::unix::fs::symlink(real.join("systemd/private"), self.0.join("systemd/private"))
            .unwrap();
        // Requests share an earlier failure for this long.
        thread::sleep(Duration::from_millis(150));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Server {
    /// Containers of this server start without a cgroup until `arrive`.
    fn early(name: &str, more: &[(&str, &str)]) -> (Self, Session) {
        let session = Session::absent(name);
        let mut environment = vec![("XDG_RUNTIME_DIR", session.0.to_str().unwrap())];
        environment.extend(more);
        let server = Self::start_with(name, &[], &environment).import_demo();
        (server, session)
    }

    /// Wait until the server has its cgroups. It asks as soon as it starts.
    pub(super) fn settle(&self) {
        let deadline = Instant::now() + TIMEOUT;
        let own = || cgroup(self.process.id() as i32);
        while !own().is_some_and(|path| path.ends_with("launcher")) {
            assert!(Instant::now() < deadline, "{:?}", own());
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn state(&self, job: &str) -> Value {
        self.call("GET", &format!("{job}/json"), 200)
    }

    fn first_process(&self, job: &str) -> i32 {
        self.state(job)["State"]["Pid"].as_i64().unwrap() as i32
    }

    /// A container with this many sleeping processes.
    fn crowd(&self, count: usize) -> String {
        let script = format!(
            "i=1; while [ $i -lt {count} ]; do sleep 300 & i=$((i+1)); done; exec sleep 300"
        );
        let job = self.launch(&["/bin/sh", "-c", &script]);
        let root = self.first_process(&job);
        let deadline = Instant::now() + 4 * TIMEOUT;
        while family(root).len() < count {
            assert!(Instant::now() < deadline, "{:?}", family(root));
            thread::sleep(Duration::from_millis(10));
        }
        job
    }
}

/// How long the first pause takes, and the longest wait of other requests.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn all_processes_pause_together() {
    if !session() {
        return;
    }
    for (early, count) in [1, 20, 200]
        .into_iter()
        .flat_map(|n| [(false, n), (true, n)])
    {
        let (mut server, session) = if early {
            Server::early("move-all", &[])
        } else {
            (Server::with_demo("pause-all"), Session::absent("unused"))
        };
        if !early {
            server.settle();
        }
        let job = server.crowd(count);
        let root = server.first_process(&job);
        let home = cgroup(root).unwrap();
        session.arrive();
        let began = Instant::now();
        let waiting = server.request("POST", &format!("{job}/pause"), "");
        let reader = thread::spawn(move || {
            read_reply(waiting, 204);
            began.elapsed()
        });
        let mut slowest = Duration::ZERO;
        while !reader.is_finished() {
            let one = Instant::now();
            server.call("GET", "/version", 200);
            slowest = slowest.max(one.elapsed());
        }
        let pause = reader.join().unwrap();
        let kind = if early { "moved" } else { "ready" };
        println!("first pause of {count} {kind} processes: {pause:?}, others waited {slowest:?}");
        assert!(slowest < Duration::from_secs(1), "{slowest:?}");
        let leaf = cgroup(root).unwrap();
        assert_eq!(leaf != home, early, "{}", leaf.display());
        let members = family(root);
        assert_eq!(members.len(), count);
        for pid in members {
            assert_eq!(cgroup(pid).as_ref(), Some(&leaf), "{pid}");
        }
        let events = fs::read_to_string(leaf.join("cgroup.events")).unwrap();
        assert!(events.contains("frozen 1"), "{events}");
        server.call("DELETE", &format!("{job}?force=true"), 204);
        server.shutdown();
        assert!(!leaf.exists());
    }
}

/// One value of a flat keyed file, or zero if the kernel does not have it.
fn counter(leaf: &Path, file: &str, key: &str) -> u64 {
    let text = fs::read_to_string(leaf.join(file)).unwrap_or_default();
    let mut lines = text.lines().filter_map(|line| line.split_once(' '));
    let value = lines.find(|(name, _)| *name == key);
    value.map_or(0, |(_, value)| value.trim().parse().unwrap())
}

/// Fail if a cgroup has any use, limit or state other than that of one small
/// container that has just started, or of none.
fn assert_fresh(leaf: &Path, processes: u64) {
    let read = |file: &str| fs::read_to_string(leaf.join(file)).unwrap_or_default();
    let name = leaf.display();
    for (file, wanted) in [
        ("memory.max", "max"),
        ("memory.low", "0"),
        ("memory.swap.max", "max"),
        ("pids.max", "max"),
        ("cpu.max", "max 100000"),
        ("cpu.weight", "100"),
        ("cpuset.cpus", ""),
        ("cpuset.mems", ""),
        ("io.max", ""),
        ("cgroup.freeze", "0"),
    ] {
        // Hosts differ in the controllers that they delegate.
        if leaf.join(file).exists() {
            assert_eq!(read(file).trim(), wanted, "{name} {file}");
        }
    }
    // memory and io are on for every container, the others on first use.
    assert!(leaf.join("memory.max").exists() && leaf.join("io.stat").exists());
    for key in ["low", "high", "max", "oom", "oom_kill", "oom_group_kill"] {
        assert_eq!(counter(leaf, "memory.events", key), 0, "{name} {key}");
    }
    assert_eq!(counter(leaf, "pids.events", "max"), 0, "{name}");
    assert_eq!(counter(leaf, "cpu.stat", "nr_throttled"), 0, "{name}");
    assert_eq!(counter(leaf, "cgroup.stat", "nr_descendants"), 0, "{name}");
    let cpu = counter(leaf, "cpu.stat", "usage_usec");
    assert!(cpu <= processes * 200_000, "{name} {cpu}");
    for (file, most) in [
        ("memory.current", 4 << 20),
        ("memory.peak", 6 << 20),
        ("pids.current", 1),
        ("pids.peak", 4),
    ] {
        let value: u64 = read(file).trim().parse().unwrap_or(0);
        assert!(value <= processes * most, "{name} {file} {value}");
    }
    let io = read("io.stat");
    let written = io.split_ascii_whitespace();
    let written: u64 = written
        .filter_map(|word| word.strip_prefix("wbytes=")?.parse::<u64>().ok())
        .sum();
    assert_eq!(written, 0, "{name} {io}");
    let members = read("cgroup.procs").lines().count() as u64;
    assert_eq!(members, processes, "{name}");
}

/// The cgroups that a server has made.
fn containers_in(parent: &Path) -> std::collections::BTreeSet<PathBuf> {
    let entries = fs::read_dir(parent).into_iter().flatten().flatten();
    let name = |path: &PathBuf| path.file_name().unwrap().to_string_lossy().into_owned();
    entries
        .map(|entry| entry.path())
        .filter(|path| name(path).starts_with("bolt-"))
        .collect()
}

/// Everything that a container leaves in its cgroup ends with it: time, peaks,
/// cached pages, kills, limits and the pause.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn containers_never_see_the_use_of_earlier_ones() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("fresh");
    server.settle();
    let parent = cgroup(server.process.id() as i32).unwrap();
    let parent = parent.parent().unwrap().to_owned();
    let leaves = || containers_in(&parent);
    let change = |job: &str, body: &str| {
        let request = server.request("POST", &format!("{job}/update"), body);
        read_reply(request, 200);
    };
    let home = |job: &str| cgroup(server.first_process(job)).unwrap();
    // Files in /dev/shm count as memory. The writable layer of a kept
    // container is on disk.
    let shm_job = |script: &str| {
        let job = server.create(
            &["/bin/sh", "-c", script],
            json!({"NetworkMode":"none", "ShmSize":128 << 20}),
        );
        server.call("POST", &format!("{job}/start"), 204);
        job
    };
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        // Use as much as possible, get limits and end while paused.
        let script = "head -c 24m /dev/zero >/dev/shm/big; i=0; \
            while [ $i -lt 40 ]; do sleep 300 & i=$((i+1)); done; while :; do :; done";
        let busy = shm_job(script);
        let used = home(&busy);
        let deadline = Instant::now() + 4 * TIMEOUT;
        while counter(&used, "cpu.stat", "usage_usec") < 300_000
            || counter(&used, "memory.stat", "shmem") < 24 << 20
            || family(server.first_process(&busy)).len() < 41
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        change(
            &busy,
            r#"{"Memory":67108864,"MemorySwap":67108864,"PidsLimit":64,"NanoCpus":500000000,"CpuShares":512}"#,
        );
        server.call("POST", &format!("{busy}/pause"), 204);
        // The kernel kills this one for its memory.
        let script = "sleep 1; head -c 64m /dev/zero >/dev/shm/big; sleep 300";
        let hungry = shm_job(script);
        let killed = home(&hungry);
        change(&hungry, r#"{"Memory":16777216,"MemorySwap":16777216}"#);
        // If that was its first process, the cgroup is gone as well.
        while counter(&killed, "memory.events", "oom_kill") == 0
            && server.state(&hungry)["State"]["OOMKilled"] != true
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        for (job, leaf) in [(busy, used), (hungry, killed)] {
            server.call("DELETE", &format!("{job}?force=true"), 204);
            seen.insert(leaf);
        }

        // More than the server keeps ready.
        let jobs: Vec<_> = (0..8)
            .map(|_| server.launch(&["/bin/sleep", "300"]))
            .collect();
        for job in &jobs {
            let leaf = home(job);
            assert_fresh(&leaf, 1);
            assert!(seen.insert(leaf), "a cgroup served two containers");
            let path = format!("{job}/stats?stream=false&one-shot=true");
            let stats = server.call("GET", &path, 200);
            let number = |part: &str, key: &str| stats[part][key].as_u64().unwrap();
            let cpu = stats["cpu_stats"]["cpu_usage"]["total_usage"].as_u64();
            assert!(cpu.unwrap() < 200_000_000, "{stats}");
            assert!(number("memory_stats", "usage") < 4 << 20, "{stats}");
            assert_eq!(number("pids_stats", "current"), 1, "{stats}");
            assert_eq!(server.state(job)["State"]["OOMKilled"], false);
        }
        // The others are waiting for their first process.
        let homes: Vec<_> = jobs.iter().map(|job| home(job)).collect();
        for leaf in leaves() {
            if !homes.contains(&leaf) {
                assert_fresh(&leaf, 0);
                assert!(!seen.contains(&leaf), "{}", leaf.display());
            }
        }
        for job in &jobs {
            server.call("POST", &format!("{job}/kill"), 204);
            server.call("POST", &format!("{job}/wait"), 200);
            assert_eq!(server.state(job)["State"]["OOMKilled"], false);
            server.call("DELETE", job, 204);
        }
    }
    // Those that have ended are gone, also while nobody asks for anything.
    let deadline = Instant::now() + TIMEOUT;
    while leaves().iter().any(|leaf| seen.contains(leaf)) {
        assert!(Instant::now() < deadline, "{:?}", leaves());
        thread::sleep(Duration::from_millis(10));
    }
    assert!(leaves().len() <= 4, "{:?}", leaves());
    server.shutdown();
    assert!(leaves().is_empty(), "{:?}", leaves());
}

/// Nobody collects this child, and the kernel cannot move what is left.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_zombie_does_not_prevent_the_move() {
    if !session() {
        return;
    }
    let (mut server, session) = Server::early("move-zombie", &[]);
    let lazy = server.launch(&["/bin/sh", "-c", "true & exec sleep 60"]);
    let root = server.first_process(&lazy);
    let deadline = Instant::now() + TIMEOUT;
    while !processes().iter().any(|p| p.1 == root && p.2 == "Z") {
        assert!(Instant::now() < deadline, "no zombie");
        thread::sleep(Duration::from_millis(5));
    }
    let home = cgroup(root);
    session.arrive();
    server.call("POST", &format!("{lazy}/pause"), 204);
    server.call("POST", &format!("{lazy}/unpause"), 204);
    assert_ne!(cgroup(root), home);
    server.call("DELETE", &format!("{lazy}?force=true"), 204);
    server.shutdown();
}

/// Every process starts the next one and exits at once, so that following
/// parents to their children can lose it.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn quickly_forking_processes_do_not_escape_the_pause() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("move-forks");
    server.settle();
    let script = "echo 'sh /tmp/next &' >/tmp/next; for i in 1 2 3; do sh /tmp/next; done; \
                  echo chains-started; while :; do sleep 0.05; done";
    let mut slowest = Duration::ZERO;
    for round in 0..10 {
        let job = server.launch(&["/bin/sh", "-c", script]);
        let root = server.first_process(&job);
        // Start acknowledges the launch before the shell has necessarily
        // spawned its three chains. Give them the full churn interval.
        signals::wait_for_log(&server, &job, "chains-started");
        thread::sleep(Duration::from_millis(50));
        let began = Instant::now();
        let waiting = server.request("POST", &format!("{job}/pause"), "");
        waiting.set_read_timeout(Some(2 * TIMEOUT)).unwrap();
        read_reply(waiting, 204);
        slowest = slowest.max(began.elapsed());
        let leaf = cgroup(root).unwrap();
        let before = family(root);
        assert!(before.len() >= 4, "round {round}: the chains died out");
        for _ in 0..10 {
            for pid in family(root) {
                assert_eq!(cgroup(pid).as_ref(), Some(&leaf), "round {round}: {pid}");
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            family(root),
            before,
            "round {round}: some processes went on"
        );
        server.call("POST", &format!("{job}/unpause"), 204);
        server.call("DELETE", &format!("{job}?force=true"), 204);
    }
    println!("slowest first pause with quick forks: {slowest:?}");
    server.shutdown();
}

/// The helper process that moves the others.
#[cfg(debug_assertions)]
fn mover(server: &Server) -> Option<i32> {
    let parent = server.process.id() as i32;
    let named = |pid: &i32| {
        fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|name| name == "bolt-mover\n")
    };
    let children = processes().into_iter().filter(|p| p.1 == parent);
    children.map(|p| p.0).find(named)
}

/// Start a request and wait until the helper has moved one process of many.
/// Returns the helper and the new cgroup as well.
#[cfg(debug_assertions)]
fn halfway(
    server: &Server,
    held: &Path,
    job: &str,
    path: &str,
    body: &str,
) -> (UnixStream, i32, PathBuf) {
    fs::write(held, "").unwrap();
    let root = server.first_process(job);
    let home = cgroup(root);
    let waiting = server.request("POST", &format!("{job}/{path}"), body);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let mut homes = family(root).into_iter().filter_map(cgroup);
        let moved = homes.find(|path| Some(path) != home.as_ref());
        if let (Some(leaf), Some(pid)) = (moved, mover(server)) {
            return (waiting, pid, leaf);
        }
        assert!(Instant::now() < deadline, "nothing moved");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Release builds cannot hold the helper.
#[cfg(debug_assertions)]
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn an_interrupted_move_changes_nothing_and_goes_on_later() {
    const COUNT: usize = 20;
    if !session() {
        return;
    }
    let held = env::temp_dir().join(format!("bolt-held-move-{}", std::process::id()));
    let _ = fs::remove_file(&held);
    let environment = [("BOLT_TEST_MOVE_HELD", held.to_str().unwrap())];
    let begin = || {
        let server = Server::start_with("move-halfway", &[], &environment).import_demo();
        server.settle();
        let job = server.crowd(COUNT);
        (server, job)
    };
    let update = r#"{"Memory":67108864,"MemorySwap":67108864}"#;
    for (path, body) in [("pause", ""), ("update", update)] {
        for killed in [true, false] {
            let (mut server, job) = begin();
            let root = server.first_process(&job);
            let (waiting, pid, _) = halfway(&server, &held, &job, path, body);
            waiting.set_read_timeout(Some(2 * TIMEOUT)).unwrap();
            if killed {
                // SAFETY: the server has not collected its helper yet.
                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            }
            let reply = read_reply(waiting, 500);
            let message = reply["message"].as_str().unwrap();
            let expected = if killed {
                "signal 9"
            } else {
                "within 5 seconds"
            };
            assert!(message.contains(expected), "{message}");
            assert_eq!(mover(&server), None);

            // Some processes are in the new cgroup, and all of them run.
            let homes: std::collections::BTreeSet<_> =
                family(root).into_iter().filter_map(cgroup).collect();
            assert_eq!(homes.len(), 2, "{homes:?}");
            for home in &homes {
                let events = fs::read_to_string(home.join("cgroup.events")).unwrap();
                assert!(events.contains("frozen 0"), "{events}");
                let limit = fs::read_to_string(home.join("memory.max")).unwrap();
                assert_eq!(limit, "max\n");
            }
            let state = server.state(&job);
            assert_eq!(state["State"]["Status"], "running");
            assert_eq!(state["State"]["Paused"], false);
            assert_eq!(state["HostConfig"]["Memory"], 0);
            let top = server.call("GET", &format!("{job}/top"), 200);
            assert_eq!(top["Processes"].as_array().unwrap().len(), COUNT);

            // The next request finishes the move.
            fs::remove_file(&held).unwrap();
            let code = if path == "pause" { 204 } else { 200 };
            let again = server.request("POST", &format!("{job}/{path}"), body);
            read_reply(again, code);
            let leaf = cgroup(root).unwrap();
            let members = family(root);
            assert_eq!(members.len(), COUNT);
            for pid in members {
                assert_eq!(cgroup(pid).as_ref(), Some(&leaf), "{pid}");
            }
            let state = server.state(&job);
            if path == "pause" {
                assert_eq!(state["State"]["Paused"], true);
            } else {
                assert_eq!(state["HostConfig"]["Memory"], 64 << 20);
                let limit = fs::read_to_string(leaf.join("memory.max")).unwrap();
                assert_eq!(limit, "67108864\n");
            }
            server.call("DELETE", &format!("{job}?force=true"), 204);
            server.shutdown();
            assert!(!leaf.exists());
        }
    }

    // A container ends at any point of the move.
    for end in ["stop", "kill", "remove"] {
        let (mut server, job) = begin();
        let (waiting, _, leaf) = halfway(&server, &held, &job, "pause", "");
        let began = Instant::now();
        match end {
            "stop" => server.call("POST", &format!("{job}/stop?t=0"), 204),
            "kill" => server.call("POST", &format!("{job}/kill"), 204),
            _ => server.call("DELETE", &format!("{job}?force=true"), 204),
        };
        assert!(began.elapsed() < Duration::from_secs(2), "{end}");
        let code = if end == "remove" { 404 } else { 409 };
        read_reply(waiting, code);
        assert_eq!(mover(&server), None, "{end}");
        assert!(!leaf.exists(), "{end}");
        fs::remove_file(&held).unwrap();
        if end != "remove" {
            server.call("DELETE", &job, 204);
        }
        server.shutdown();
    }

    // A command waits for the move, and the pause includes its processes.
    let (mut server, job) = begin();
    let root = server.first_process(&job);
    let body = json!({"Cmd":["/bin/sleep","300"]}).to_string();
    let exec = server.request("POST", &format!("{job}/exec"), &body);
    let exec = read_reply(exec, 201)["Id"].as_str().unwrap().to_owned();
    let (waiting, ..) = halfway(&server, &held, &job, "pause", "");
    let start = server.request("POST", &format!("/exec/{exec}/start"), r#"{"Detach":true}"#);
    thread::sleep(Duration::from_millis(50));
    let shown = server.call("GET", &format!("/exec/{exec}/json"), 200);
    assert_eq!(shown["Running"], false, "{shown}");
    fs::remove_file(&held).unwrap();
    read_reply(waiting, 204);
    // The pause can finish first, and then it refuses the command.
    let mut reply = String::new();
    (&start).read_to_string(&mut reply).unwrap();
    let leaf = cgroup(root).unwrap();
    if reply.starts_with("HTTP/1.1 200") {
        let shown = server.call("GET", &format!("/exec/{exec}/json"), 200);
        let pid = shown["Pid"].as_i64().unwrap() as i32;
        assert_eq!(cgroup(pid), Some(leaf));
    } else {
        assert!(reply.starts_with("HTTP/1.1 409"), "{reply}");
    }
    server.shutdown();
}

/// A container without limits can still meet one of its surroundings.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn kills_by_a_limit_of_the_parent_are_reported() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("parent-limit");
    server.settle();
    let launcher = cgroup(server.process.id() as i32).unwrap();
    let parent = launcher.parent().unwrap();
    fs::write(parent.join("memory.swap.max"), "0").unwrap();
    fs::write(parent.join("memory.max"), "96M").unwrap();
    // The kernel ends the first process, or only one of its children.
    for (script, code) in [
        ("exec tail /dev/zero", 137),
        ("tail /dev/zero; exit 3", 3),
        ("exit 4", 4),
    ] {
        let job = server.launch(&["/bin/sh", "-c", script]);
        let exit = server.call("POST", &format!("{job}/wait"), 200);
        let state = server.state(&job);
        let hungry = script.contains("tail");
        assert_eq!(state["State"]["OOMKilled"], hungry, "{script} {state}");
        assert_eq!(exit["StatusCode"], code, "{script} {state}");
        server.call("DELETE", &job, 204);
    }
    server.shutdown();
}

/// A server without a quiet moment gets a helper that makes the cgroups. It
/// may die at any time, and it ends when the server is quiet again.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_helper_makes_cgroups_only_under_load() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("busy");
    server.settle();
    let pid = server.process.id() as i32;
    let parent = cgroup(pid).unwrap().parent().unwrap().to_owned();
    let helper = || {
        let children = processes().into_iter().filter(|p| p.1 == pid && p.2 != "Z");
        let name = |pid: &i32| fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        children
            .map(|p| p.0)
            .find(|pid| name(pid) == "bolt-cgroups\n")
    };
    assert_eq!(helper(), None);
    let deadline = Instant::now() + 6 * TIMEOUT;
    let done = std::sync::atomic::AtomicBool::new(false);
    let over = || done.load(std::sync::atomic::Ordering::Relaxed);
    let mut killed = std::collections::BTreeSet::new();
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while !over() && Instant::now() < deadline {
                    let job = server.launch(&["/bin/sh", "-c", "exit 7"]);
                    let exit = server.call("POST", &format!("{job}/wait"), 200);
                    assert_eq!(exit["StatusCode"], 7);
                    server.call("DELETE", &job, 204);
                }
            });
        }
        // Another one starts after the first has died.
        while killed.len() < 3 && Instant::now() < deadline {
            if let Some(pid) = helper() {
                // SAFETY: a signal to a process that belongs to this test.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                killed.insert(pid);
            }
            thread::sleep(Duration::from_millis(20));
        }
        while helper().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    assert_eq!(killed.len(), 3, "the server was never busy enough");
    // Everything goes while nobody asks for anything.
    let deadline = Instant::now() + TIMEOUT;
    while helper().is_some() || containers_in(&parent).len() > 4 {
        assert!(Instant::now() < deadline, "{:?}", containers_in(&parent));
        thread::sleep(Duration::from_millis(10));
    }
    server.shutdown();
    assert!(containers_in(&parent).is_empty());
}

/// Requests that meet a change in progress act after it or get a conflict.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn requests_for_a_container_that_is_being_paused_stay_in_order() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("pause-order");
    server.settle();
    let status = |mut stream: UnixStream| {
        let mut data = String::new();
        stream.read_to_string(&mut data).unwrap();
        data[9..12].parse::<u16>().unwrap()
    };
    let job = server.crowd(150);
    let leaf = cgroup(server.first_process(&job)).unwrap();
    for _ in 0..20 {
        for (action, paused) in [("pause", true), ("unpause", false)] {
            let ask = || server.request("POST", &format!("{job}/{action}"), "");
            let (one, other) = (ask(), ask());
            let mut answers = [status(one), status(other)];
            answers.sort_unstable();
            assert_eq!(answers, [204, 409], "{action}");
            assert_eq!(server.state(&job)["State"]["Paused"], paused);
            let value = fs::read_to_string(leaf.join("cgroup.freeze")).unwrap();
            assert_eq!(value.trim() == "1", paused);
            assert!(!paused || counter(&leaf, "cgroup.events", "frozen") == 1);
        }
    }
    // A signal continues the container, also right after the pause began.
    for _ in 0..10 {
        let pause = server.request("POST", &format!("{job}/pause"), "");
        let signal = server.request("POST", &format!("{job}/kill?signal=WINCH"), "");
        assert_eq!(status(signal), 204);
        assert_eq!(status(pause), 204);
        // The server can have accepted the two connections in either order.
        if server.state(&job)["State"]["Paused"] == true {
            server.call("POST", &format!("{job}/unpause"), 204);
        }
        let value = fs::read_to_string(leaf.join("cgroup.freeze")).unwrap();
        assert_eq!(value.trim(), "0");
    }
    server.call("POST", &format!("{job}/pause"), 204);
    server.call("POST", &format!("{job}/kill"), 204);
    server.call("POST", &format!("{job}/wait"), 200);
    server.call("DELETE", &job, 204);
    server.shutdown();
}
