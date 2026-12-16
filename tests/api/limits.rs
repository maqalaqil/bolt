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

    // Nobody collects this child, and the kernel cannot move what is left.
    let lazy = server.launch(&["/bin/sh", "-c", "true & exec sleep 60"]);
    let deadline = Instant::now() + TIMEOUT;
    while !server
        .call("GET", &format!("{lazy}/top?ps_args=-o%20pid,stat"), 200)
        .to_string()
        .contains("\"Z\"")
    {
        assert!(Instant::now() < deadline, "no zombie");
        thread::sleep(Duration::from_millis(5));
    }
    server.call("POST", &format!("{lazy}/pause"), 204);
    server.call("POST", &format!("{lazy}/unpause"), 204);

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
fn session() -> bool {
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
    server.shutdown();
}
