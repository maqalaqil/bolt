use super::*;

/// Read chunks of a stats stream as JSON lines.
fn stats_lines(server: &Server, job: &str) -> impl Iterator<Item = Value> {
    let mut reader = BufReader::new(server.request("GET", &format!("{job}/stats"), ""));
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
    }
    std::iter::from_fn(move || {
        let chunk = read_chunk(&mut reader);
        (!chunk.is_empty()).then(|| serde_json::from_slice(&chunk).unwrap())
    })
}

/// Count to a file so that a stopped process is visible from outside.
const COUNTER: &str = "i=0; while :; do i=$((i+1)); echo $i; sleep 0.01; done";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn pause_stops_every_process_until_unpause() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("pause");
    // This container starts without limits and so without a cgroup.
    let job = server.launch(&["/bin/sh", "-c", COUNTER]);
    let lines = || server.logs(&job, "stdout=1", false)[0].len();
    let wait_for = |more: bool| {
        let before = lines();
        let deadline = Instant::now() + TIMEOUT;
        while more && lines() == before {
            assert!(Instant::now() < deadline, "no output");
            thread::sleep(Duration::from_millis(5));
        }
        before
    };
    wait_for(true);
    server.call("POST", &format!("{job}/unpause"), 409);
    server.call("POST", &format!("{job}/pause"), 204);
    server.call("POST", &format!("{job}/pause"), 409);
    let stopped = wait_for(false);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(lines(), stopped);
    let state = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(state["State"]["Status"], "paused");
    assert_eq!(state["State"]["Running"], true);
    let listed = server.call("GET", "/containers/json", 200);
    assert_eq!(listed[0]["State"], "paused");
    assert_eq!(server.call("GET", "/info", 200)["ContainersPaused"], 1);
    // An exec would never finish, so it must not start.
    let exec = r#"{"Cmd":["true"],"AttachStdout":true}"#;
    read_reply(server.request("POST", &format!("{job}/exec"), exec), 409);
    server.call("POST", &format!("{job}/unpause"), 204);
    wait_for(true);
    // A stop has to reach a paused container as well.
    server.call("POST", &format!("{job}/pause"), 204);
    server.call("POST", &format!("{job}/stop?t=0"), 204);
    server.call("POST", &format!("{job}/pause"), 409);

    // A busy container with a small share of one CPU is throttled.
    let busy = server.create(
        &["/bin/sh", "-c", "while :; do :; done"],
        json!({"NetworkMode":"none", "NanoCpus":50_000_000}),
    );
    server.call("POST", &format!("{busy}/start"), 204);
    let throttled = || {
        let path = format!("{busy}/stats?stream=false&one-shot=true");
        let stats = server.call("GET", &path, 200);
        let data = &stats["cpu_stats"]["throttling_data"];
        let value = |key: &str| data[key].as_u64().unwrap();
        value("periods") > 0 && value("throttled_periods") > 0 && value("throttled_time") > 0
    };
    let deadline = Instant::now() + TIMEOUT;
    while !throttled() {
        assert!(Instant::now() < deadline, "no throttling reported");
        thread::sleep(Duration::from_millis(20));
    }
    server.call("DELETE", &format!("{busy}?force=1"), 204);

    // A server that stops gives a paused container its time to stop as well.
    let script =
        "trap 'echo saved >/state/done; exit 0' TERM; echo ready; while :; do sleep 0.02; done";
    let host = json!({"NetworkMode":"none","Binds":["state:/state"]});
    let last = server.create(&["/bin/sh", "-c", script], host);
    server.call("POST", &format!("{last}/start"), 204);
    signals::wait_for_log(&server, &last, "ready");
    server.call("POST", &format!("{last}/pause"), 204);
    let began = Instant::now();
    // SAFETY: the server child has not been reaped.
    assert_eq!(
        unsafe { libc::kill(server.process.id() as _, libc::SIGTERM) },
        0
    );
    assert!(server.process.wait().unwrap().success());
    assert!(began.elapsed() < Duration::from_secs(3));
    let saved = fs::read_to_string(server.base.join("volumes/state/done"));
    assert_eq!(saved.unwrap(), "saved\n");
}

/// A process that waits for a device stops late. Only the pause request may
/// wait for it. Release builds cannot imitate such a process.
#[cfg(debug_assertions)]
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_slow_pause_holds_up_no_other_request() {
    if !session() {
        return;
    }
    let held = env::temp_dir().join(format!("bolt-held-pause-{}", std::process::id()));
    let _ = fs::remove_file(&held);
    let path = held.to_str().unwrap();
    let mut server =
        Server::start_with("slow-pause", &[], &[("BOLT_TEST_PAUSE_HELD", path)]).import_demo();
    let job = server.launch(&["/bin/sleep", "300"]);
    // The first pause also moves the container into a cgroup, and until then
    // it is not paused. See tests/api/moving.rs for that part.
    server.call("POST", &format!("{job}/pause"), 204);
    server.call("POST", &format!("{job}/unpause"), 204);
    let mut first = Vec::new();
    let mut during = Vec::new();
    for _ in 0..5 {
        fs::write(&held, "").unwrap();
        let waiting = server.request("POST", &format!("{job}/pause"), "");
        thread::sleep(Duration::from_millis(5));
        waiting.set_nonblocking(true).unwrap();
        for n in 0..10 {
            let began = Instant::now();
            let state = server.call("GET", &format!("{job}/json"), 200);
            let took = began.elapsed();
            if n == 0 {
                first.push(took);
            }
            // Count a request only if the pause was still waiting after it.
            let error = (&waiting).read(&mut [0; 1]).err();
            if error.map(|e| e.kind()) != Some(std::io::ErrorKind::WouldBlock) {
                break;
            }
            assert_eq!(state["State"]["Paused"], true);
            during.push(took);
        }
        fs::remove_file(&held).unwrap();
        waiting.set_nonblocking(false).unwrap();
        read_reply(waiting, 204);
        server.call("POST", &format!("{job}/unpause"), 204);
    }
    during.sort();
    println!(
        "inspect during a slow pause: {} answered, median {:?}, first of each pause {first:?}",
        during.len(),
        during.get(during.len() / 2)
    );
    // A server that waits itself makes the first request of every pause wait
    // for about 100 ms. One slow answer can also come from a busy machine.
    first.sort();
    assert!(first[2] < Duration::from_millis(50), "{first:?}");
    assert!(during.len() >= 20, "{}", during.len());

    // The wait is bounded, and unpause ends it.
    fs::write(&held, "").unwrap();
    server.call("POST", &format!("{job}/pause"), 204);
    server.call("POST", &format!("{job}/pause"), 409);
    server.call("POST", &format!("{job}/unpause"), 204);
    let waiting = server.request("POST", &format!("{job}/pause"), "");
    while server.call("GET", &format!("{job}/json"), 200)["State"]["Paused"] == false {
        thread::sleep(Duration::from_millis(1));
    }
    server.call("POST", &format!("{job}/unpause"), 204);
    read_reply(waiting, 204);
    let state = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(state["State"]["Paused"], false);
    fs::remove_file(&held).unwrap();
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn update_changes_a_running_container_and_survives_restart() {
    if !session() {
        return;
    }
    let mut server = Server::with_demo("update");
    let job = server.launch(&["/bin/sleep", "60"]);
    let update = |body: Value, code: u16| {
        let request = server.request("POST", &format!("{job}/update"), &body.to_string());
        read_reply(request, code)
    };
    let host = || server.call("GET", &format!("{job}/json"), 200)["HostConfig"].clone();
    assert_eq!(host()["Memory"], 0);
    let reply = update(
        json!({"Memory":64 << 20, "PidsLimit":8, "CpuShares":0}),
        200,
    );
    assert_eq!(reply["Warnings"], json!([]));
    // Read the kernel's values, not the server's record.
    let pid = server.call("GET", &format!("{job}/json"), 200)["State"]["Pid"].clone();
    let membership = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let leaf = PathBuf::from("/sys/fs/cgroup").join(membership.trim().trim_start_matches("0::/"));
    let kernel = |file: &str| {
        fs::read_to_string(leaf.join(file))
            .unwrap()
            .trim()
            .to_owned()
    };
    assert_eq!(
        (kernel("memory.max").as_str(), kernel("pids.max").as_str()),
        ("67108864", "8")
    );
    update(json!({"PidsLimit":-1, "NanoCpus":500_000_000}), 200);
    assert_eq!(kernel("pids.max"), "max");
    assert_eq!(kernel("cpu.max"), "50000 100000");
    assert_eq!(kernel("memory.max"), "67108864");
    update(json!({"Memory":1}), 400);
    update(json!({"BlkioWeight":100}), 400);
    update(json!({"Nonsense":1}), 400);
    assert_eq!(host()["NanoCpus"], 500_000_000);
    server.call("POST", &format!("{job}/restart?t=0"), 204);
    let pid = server.call("GET", &format!("{job}/json"), 200)["State"]["Pid"].clone();
    let max = fs::read_to_string(format!("/proc/{pid}/root/sys/fs/cgroup/memory.max"));
    assert_eq!(max.unwrap(), "67108864\n");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn stats_and_top_need_no_limits() {
    let mut server = Server::with_demo("stats");
    let job = server.launch(&["/bin/sh", "-c", "sleep 61 & while :; do :; done"]);
    let cpu = |value: &Value| {
        let part = |key: &str, field: &str| value[key][field].as_u64().unwrap() as f64;
        let used = |key: &str| value[key]["cpu_usage"]["total_usage"].as_u64().unwrap() as f64;
        (used("cpu_stats") - used("precpu_stats")) * part("cpu_stats", "online_cpus")
            / (part("cpu_stats", "system_cpu_usage") - part("precpu_stats", "system_cpu_usage"))
    };
    let single = server.call("GET", &format!("{job}/stats?stream=false"), 200);
    let busy = cpu(&single);
    assert!((0.05..1.5).contains(&busy), "{busy}: {single}");
    assert!(single["memory_stats"]["usage"].as_u64().unwrap() > 0);
    assert!(single["pids_stats"]["current"].as_u64().unwrap() >= 2);
    server.call("GET", &format!("{job}/stats?stream=0&one-shot=1"), 200);
    server.call("GET", &format!("{job}/stats?other=1"), 400);

    let mut stream = stats_lines(&server, &job);
    let first = stream.next().unwrap();
    assert_eq!(first["precpu_stats"]["cpu_usage"]["total_usage"], 0);
    assert!(cpu(&stream.next().unwrap()) > 0.05);

    let top = server.call("GET", &format!("{job}/top"), 200);
    assert_eq!(top["Titles"][1], "PID");
    let commands: Vec<_> = top["Processes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row[0].as_str().unwrap(), row[7].as_str().unwrap()))
        .collect();
    assert!(commands.contains(&("root", "sleep 61")), "{commands:?}");
    let top = server.call("GET", &format!("{job}/top?ps_args=-o%20pid,comm"), 200);
    assert_eq!(top["Titles"], json!(["PID", "COMMAND"]));
    server.call("GET", &format!("{job}/top?ps_args=--nonsense"), 400);

    server.call("POST", &format!("{job}/stop?t=0"), 204);
    assert!(stream.all(|_| true), "the stream ends with the container");
    server.call("GET", &format!("{job}/top"), 409);
    let stopped = server.call("GET", &format!("{job}/stats?stream=false"), 200);
    assert_eq!(stopped["memory_stats"], json!({}));
    server.shutdown();
}

/// Whether the server can obtain a delegated cgroup on this host.
pub(super) fn session() -> bool {
    use std::os::unix::fs::MetadataExt;
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map_or_else(|| format!("/run/user/{uid}").into(), PathBuf::from);
    base.join("systemd/private").exists()
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn limits_apply_and_appear_in_inspect() {
    let mut server = Server::with_demo("limits");
    let host = json!({
        "NetworkMode":"none", "Memory":64 << 20, "MemorySwap":64 << 20,
        "MemoryReservation":32 << 20, "NanoCpus":375_000_000, "CpuShares":512,
        "CpusetCpus":"0", "PidsLimit":8, "ShmSize":2 << 20,
        "Ulimits":[{"Name":"nofile","Soft":64,"Hard":128}]
    });
    let job = server.create(
        &[
            "/bin/sh",
            "-ec",
            "cd /sys/fs/cgroup; cat memory.max memory.swap.max pids.max cpu.max; ulimit -n; \
             df -k /dev/shm | awk 'NR==2 {print $2}'",
        ],
        host.clone(),
    );
    let shown = server.call("GET", &format!("{job}/json"), 200);
    for (key, value) in host.as_object().unwrap() {
        assert_eq!(shown["HostConfig"][key], *value, "{key}");
    }
    assert_eq!(shown["State"]["OOMKilled"], false);
    if session() {
        let info = server.call("GET", "/info", 200);
        for key in ["MemoryLimit", "SwapLimit", "CpuCfsQuota", "PidsLimit"] {
            assert_eq!(info[key], true, "{key}");
        }
        server.call("POST", &format!("{job}/start"), 204);
        let exit = server.call("POST", &format!("{job}/wait"), 200);
        let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
        assert_eq!(exit["StatusCode"], 0, "{}", String::from_utf8_lossy(&err));
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "67108864\n0\n8\n37500 100000\n64\n2048\n"
        );

        // Scratch files count as memory, so the kernel ends this job.
        let hungry = server.create(
            &["/bin/sh", "-c", "head -c 64m /dev/zero >/tmp/big"],
            json!({"NetworkMode":"none", "Memory":16 << 20, "MemorySwap":16 << 20}),
        );
        server.call("POST", &format!("{hungry}/start"), 204);
        let exit = server.call("POST", &format!("{hungry}/wait"), 200);
        assert_ne!(exit["StatusCode"], 0);
        let state = server.call("GET", &format!("{hungry}/json"), 200);
        assert_eq!(state["State"]["OOMKilled"], true);
    }
    for host in [
        json!({"Memory":1}),
        json!({"MemorySwap":1 << 30}),
        json!({"NanoCpus":1_000_000_000, "CpuQuota":50_000}),
        json!({"CpusetCpus":"first"}),
        json!({"Ulimits":[{"Name":"nofile","Soft":2,"Hard":1}]}),
    ] {
        let mut host = host;
        host["NetworkMode"] = json!("none");
        let body = json!({"Image":"demo","Cmd":["true"],"HostConfig":host});
        let reply = server.request("POST", "/v1.44/containers/create", &body.to_string());
        read_reply(reply, 400);
    }
    server.shutdown();

    let mut server = Server::without_cgroups("limits-none");
    let info = server.call("GET", "/info", 200);
    assert!(info["MemoryLimit"].is_null());
    // The answer says what the host lacks.
    let host = json!({"NetworkMode":"none", "Memory":64 << 20});
    let job = server.create(&["true"], host);
    let reply = server.call("POST", &format!("{job}/start"), 500);
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("BOLT_CGROUP_PARENT"), "{message}");
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_hung_systemd_holds_up_only_limited_containers() {
    // This manager accepts connections and never answers.
    let runtime = env::temp_dir().join(format!("bolt-hung-systemd-{}", std::process::id()));
    fs::create_dir_all(runtime.join("systemd")).unwrap();
    let manager = runtime.join("systemd/private");
    let silent = std::os::unix::net::UnixListener::bind(&manager).unwrap();
    let environment = [("XDG_RUNTIME_DIR", runtime.to_str().unwrap())];
    // The server asks for a cgroup when it starts, and the others join in.
    let began = Instant::now();
    let mut server = Server::start_with("hung-systemd", &[], &environment).import_demo();
    let host = json!({"NetworkMode":"none", "Memory":64 << 20});
    let limited: Vec<_> = (0..3)
        .map(|_| server.create(&["/bin/sleep", "300"], host.clone()))
        .collect();
    // Pausing a container without limits needs a cgroup as well.
    let plain = server.launch(&["/bin/sleep", "300"]);
    let mut waiting = vec![server.request("POST", &format!("{plain}/pause"), "")];
    for job in &limited {
        waiting.push(server.request("POST", &format!("{job}/start"), ""));
        // The later ones join the first one's request.
        thread::sleep(Duration::from_millis(200));
    }
    let mut slowest = Duration::ZERO;
    for _ in 0..10 {
        let one = Instant::now();
        server.call("GET", "/containers/json", 200);
        let other = server.launch(&["/bin/true"]);
        server.call("POST", &format!("{other}/wait"), 200);
        slowest = slowest.max(one.elapsed());
    }
    let others = began.elapsed();
    println!("10 other containers during the wait: {others:?}, slowest {slowest:?}");
    // All of that happened before systemd's time was up.
    for stream in &waiting {
        stream.set_nonblocking(true).unwrap();
        let error = (&*stream).read(&mut [0; 1]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{others:?}");
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(2 * TIMEOUT)).unwrap();
    }
    for stream in waiting {
        let reply = read_reply(stream, 500);
        let message = reply["message"].as_str().unwrap();
        assert!(message.contains("within 5 seconds"), "{message}");
    }
    let took = began.elapsed();
    assert!(took >= Duration::from_secs(5), "{took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
    let state = server.call("GET", &format!("{}/json", limited[0]), 200);
    assert_eq!(state["State"]["Running"], false);
    let state = server.call("GET", &format!("{plain}/json"), 200);
    assert_eq!(state["State"]["Status"], "running");

    // A failure is not final. A later start asks again.
    drop(silent);
    fs::remove_file(&manager).unwrap();
    thread::sleep(Duration::from_millis(200));
    let reply = server.call("POST", &format!("{}/start", limited[0]), 500);
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("no systemd user session"), "{message}");
    server.shutdown();
    fs::remove_dir_all(&runtime).unwrap();
}
