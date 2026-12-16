use super::*;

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
    let mut server = Server::start_with("hung-systemd", &[], &environment).import_demo();
    let host = json!({"NetworkMode":"none", "Memory":64 << 20});
    let limited: Vec<_> = (0..3)
        .map(|_| server.create(&["/bin/sleep", "300"], host.clone()))
        .collect();
    let began = Instant::now();
    let mut waiting = Vec::new();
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
