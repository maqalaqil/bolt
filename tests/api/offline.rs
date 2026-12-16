//! Holding a finished network namespace briefly must never make it available
//! to another job, delay a waiter or leave the namespace pinned indefinitely.
use super::{demux, limits::session, read_chunk, server_helper, Server, TIMEOUT};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

// Some LinuxKit kernels create dormant tunnels in a fresh namespace. Test
// the link state and routes without assuming an exact interface count.
const PROBE: &str = r#"
    test "$$" -eq 1
    links=$(ip link show)
    if echo "$links" | grep -Eq '[<,]UP[,>]'; then exit 81; fi
    routes=$(ip route show)
    test -z "$routes"
    test ! -e /tmp/offline-probe
    echo "$1" >/tmp/offline-probe
    readlink /proc/self/ns/net
    if test "$1" = hold; then exec sleep 60; fi
    exit "$1"
"#;

fn namespace(bytes: &[u8]) -> PathBuf {
    let value = std::str::from_utf8(bytes).unwrap().trim();
    assert!(
        value.starts_with("net:[") && value.ends_with(']'),
        "{value:?}"
    );
    PathBuf::from(value)
}

fn daemon_handles(server: &Server) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(format!("/proc/{}/fd", server.process.id()))
        .unwrap()
        .filter_map(|entry| match fs::read_link(entry.unwrap().path()) {
            Ok(target) => Some(target),
            // A descriptor can close between enumeration and readlink.
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => panic!("reading daemon descriptor: {e}"),
        })
}

fn wait_for_release(server: &Server, retired: &HashSet<PathBuf>) {
    // No API traffic during this check. Even a partially filled batch must
    // expire without a subsequent request to wake the server.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let pinned = daemon_handles(server).find(|target| retired.contains(target));
        let Some(pinned) = pinned else { return };
        assert!(Instant::now() < deadline, "still holding {pinned:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, procfs and Linux user namespaces"]
fn offline_jobs_keep_distinct_networks_and_release_them_while_idle() {
    let mut server = Server::with_demo("offline-net");
    let host = fs::read_link("/proc/self/ns/net").unwrap();
    let mut live = HashSet::new();
    let jobs = std::array::from_fn::<_, 2, _>(|_| {
        let job = server.launch(&["sh", "-ec", PROBE, "--", "hold"]);
        let mut output = server.follow(&job, "stdout=1");
        let net = namespace(&demux(&read_chunk(&mut output))[0]);
        assert_ne!(net, host);
        assert!(live.insert(net), "two live jobs shared a network");
        job
    });

    // Keep both long jobs running across a burst of concurrent clients.
    // Only compare namespace IDs among overlapping jobs because Linux may
    // recycle an ID once a network namespace has been destroyed.
    let mut retired = thread::scope(|scope| {
        let server = &server;
        let clients = [0, 7, 23, 42].map(|code| {
            scope.spawn(move || {
                let job = server.launch(&["sh", "-ec", PROBE, "--", &code.to_string()]);
                let result = server.call("POST", &format!("{job}/wait"), 200);
                assert_eq!(result["StatusCode"], code);
                let net = namespace(&server.logs(&job, "stdout=1", false)[0]);
                server.call("DELETE", &job, 204);
                net
            })
        });
        clients
            .into_iter()
            .map(|c| c.join().unwrap())
            .collect::<HashSet<_>>()
    });
    assert!(!retired.contains(&host));
    assert!(retired.is_disjoint(&live));
    for job in jobs {
        let waiter = server.next_exit(&job);
        server.call("DELETE", &format!("{job}?force=1"), 204);
        let exit: Value = serde_json::from_reader(waiter).unwrap();
        assert_eq!(exit["StatusCode"], 137);
    }
    retired.extend(live);
    wait_for_release(&server, &retired);
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, procfs and Linux user namespaces"]
fn same_image_starts_release_idle_workers_and_pins_while_one_job_runs() {
    const COMMAND: &str = r#"
        test "$$" -eq 1
        if test -e /tmp/bolt-owner; then
            read -r owner </tmp/bolt-owner
            test "$owner" = live && test "$1" = live || exit 91
            echo restored
            exit 42
        fi
        echo "$1" >/tmp/bolt-owner
        read -r owner </tmp/bolt-owner
        echo "$owner"
        if test "$1" = live; then exec sleep 60; fi
        exit "$2"
    "#;
    for disabled in [false, true] {
        let options: &[&str] = if disabled { &["--no-standby"] } else { &[] };
        let mut server = Server::with_demo_options("offline-live", options);
        let daemon = server.process.id();
        let children =
            || fs::read_to_string(format!("/proc/{daemon}/task/{daemon}/children")).unwrap();
        let run = |index: usize| {
            let token = format!("job-{index}");
            let code = index % 17;
            let job = server.launch(&["sh", "-ec", COMMAND, "--", &token, &code.to_string()]);
            let exit = server.call("POST", &format!("{job}/wait"), 200);
            assert_eq!(exit["StatusCode"], code, "{token}");
            let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
            assert_eq!(out, format!("{token}\n").as_bytes());
            assert!(err.is_empty(), "{token}: {err:?}");
            server.call("DELETE", &job, 204);
        };

        // Exercise a sustained stream with identical filesystem options.
        // Quotas and kernel features may legitimately keep standby disabled.
        let expect_spares = !disabled && std::env::var_os("BOLT_TEST_EXPECT_STANDBY").is_some();
        let mut saw_spares = false;
        for index in 0..208 {
            run(index);
            // A reserve can drain between any two requests. Observe it
            // during the burst, independently of its final occupancy.
            if expect_spares && !saw_spares && index >= 64 {
                saw_spares = children().split_whitespace().count() > 1;
            }
        }
        if disabled {
            // Check immediately, before idle expiry could hide a spare.
            // Deleting files of removed containers has its own helper.
            let standby: Vec<_> = children()
                .split_whitespace()
                .filter(|pid| {
                    let command = || fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                    if command().is_empty() {
                        return false; // It has just exited.
                    }
                    // Any helper looks like the server until it executes. A
                    // spare worker still does a moment later.
                    thread::sleep(Duration::from_millis(5));
                    let command = command();
                    !command.is_empty() && !server_helper(pid)
                })
                .map(str::to_owned)
                .collect();
            assert!(standby.is_empty(), "unexpected standby child {standby:?}");
        } else if expect_spares {
            assert!(saw_spares, "reserve did not activate during the burst");
        }
        let live = server.launch(&["sh", "-ec", COMMAND, "--", "live"]);
        let mut output = server.follow(&live, "stdout=1");
        assert_eq!(demux(&read_chunk(&mut output))[0], b"live\n");
        drop(output);
        let inspect = format!("{live}/json");
        let pid = server.call("GET", &inspect, 200)["State"]["Pid"]
            .as_u64()
            .unwrap();
        assert!(pid > 1);
        for index in 208..216 {
            run(index);
        }

        // No more requests until cleanup finishes. The user's running job
        // owns its mount tree and does not need a second reference in Bolt.
        let expected_child = pid.to_string();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            // The helper that deletes files waits for the disk as long as
            // the disk needs.
            let remaining: Vec<_> = children()
                .split_whitespace()
                .filter(|pid| !server_helper(pid))
                .map(str::to_owned)
                .collect();
            let pin = daemon_handles(&server).find(|target| {
                let name = target.as_os_str().as_encoded_bytes();
                name.starts_with(b"mnt:[") || name.starts_with(b"net:[")
            });
            if remaining == [expected_child.as_str()] && pin.is_none() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected only job {pid}, found children {remaining:?}, pin {pin:?}, options {options:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.call("GET", &inspect, 200)["State"]["Pid"], pid);
        // Dispatch and the ordinary launch path must preserve the same
        // writable layer, even after idle worker cleanup.
        let waiter = server.next_exit(&live);
        server.call("POST", &format!("{live}/restart?t=0"), 204);
        let exit: Value = serde_json::from_reader(waiter).unwrap();
        assert_eq!(exit["StatusCode"], 137);
        assert_eq!(
            server.call("POST", &format!("{live}/wait"), 200)["StatusCode"],
            42
        );
        assert_eq!(
            server.logs(&live, "stdout=1", false)[0],
            b"live\nrestored\n"
        );
        server.call("DELETE", &live, 204);
        server.shutdown();
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, procfs and Linux user namespaces"]
fn sustained_offline_starts_keep_job_inputs_separate_and_release_idle_resources() {
    use serde_json::json;
    use std::process::Command;

    let mut server = Server::with_demo("offline-sustained");
    // A different rootfs catches dispatch of the previous image even when
    // the argv and environment are correct. Neither image needs a registry.
    let status = Command::new(env!("CARGO_BIN_EXE_bolt"))
        .env("BOLT_HOME", &server.base)
        .args([
            "snapshot",
            "demo",
            "other",
            "sh",
            "-ec",
            "echo other >/etc/bolt-image",
        ])
        .status()
        .unwrap();
    assert!(status.success());

    const CHECK: &str = r#"
        test "$$" -eq 1
        test ! -e /tmp/bolt-job
        if touch /tmp/bolt-job 2>/dev/null; then mode=rw; else mode=ro; fi
        image=demo
        if test -e /etc/bolt-image; then read -r image </etc/bolt-image; fi
        read -r host </proc/sys/kernel/hostname
        if test -p /proc/self/fd/0; then
            input=pipe
        else
            test -c /proc/self/fd/0
            input=null
        fi
        printf '%s:%s:%s:%s:%s:%s' "$1" "$host" "$PWD" "$image" "$mode" "$input"
        printf '%s' "$TOKEN" >&2
        exit "$2"
    "#;

    // The close-delimited response fences the fixture's startup connection.
    if session() {
        // The few cgroups that the server keeps ready are part of its baseline.
        server.settle();
    }
    server.call("GET", "/version", 200);
    let pid = server.process.id();
    let fds = || fs::read_dir(format!("/proc/{pid}/fd")).unwrap().count();
    let baseline = fds();
    let run = |id: usize| {
        let image = ["demo", "other"][id % 2];
        let readonly = id & 2 != 0;
        let mode = if readonly { "ro" } else { "rw" };
        let cwd = ["/tmp", "/etc"][(id / 4) % 2];
        let code = [0, 7, 23, 42, 61][id % 5];
        // Mix jobs requiring a dedicated input pipe into ordinary launches.
        let open = id.is_multiple_of(17);
        let input = if open { "pipe" } else { "null" };
        let job = server.create_body(&json!({
            "Image":image, "WorkingDir":cwd, "Hostname":format!("host-{id}"),
            "Cmd":["sh","-ec",CHECK,"--",format!("arg-{id}"),code.to_string()],
            "Env":[format!("TOKEN=value {id}")], "OpenStdin":open,
            "HostConfig":{"NetworkMode":"none","ReadonlyRootfs":readonly}
        }));
        server.call("POST", &format!("{job}/start"), 204);
        let result = server.call("POST", &format!("{job}/wait"), 200);
        let [out, err] = server.logs(&job, "stdout=1&stderr=1", false);
        assert_eq!(
            result["StatusCode"],
            code,
            "job {id}: {}",
            String::from_utf8_lossy(&err)
        );
        let expected = format!("arg-{id}:host-{id}:{cwd}:{image}:{mode}:{input}");
        assert_eq!(out, expected.as_bytes(), "job {id}");
        assert_eq!(err, format!("value {id}").as_bytes(), "job {id}");
        server.call("DELETE", &job, 204);
    };
    thread::scope(|scope| {
        for lane in 0..4 {
            let run = &run;
            scope.spawn(move || {
                for i in 0..64 {
                    run(lane * 64 + i);
                }
            });
        }
    });
    assert_eq!(server.call("GET", "/containers/json?all=1", 200), json!([]));

    // Idle cleanup must complete without another API request or daemon exit.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
        let (helpers, children): (Vec<_>, Vec<_>) = children
            .split_whitespace()
            .partition(|pid| server_helper(pid));
        // The record writer keeps one socket. It starts only if a job
        // lasted long enough for its record to be written.
        let writer = helpers.iter().any(|pid| {
            let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&command).contains("__records")
        });
        let count = fds();
        if children.is_empty() && count <= baseline + usize::from(writer) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "idle daemon has children {children:?} and {count} fds (baseline {baseline})"
        );
        thread::sleep(Duration::from_millis(10));
    }
    server.shutdown();
}
