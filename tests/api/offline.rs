//! Holding a finished network namespace briefly must never make it available
//! to another job, delay a waiter or leave the namespace pinned indefinitely.
use super::{demux, read_chunk, Server, TIMEOUT};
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

fn wait_for_release(server: &Server, retired: &HashSet<PathBuf>) {
    // No API traffic during this check. Even a partially filled batch must
    // expire without a subsequent request to wake the server.
    let fd_dir = format!("/proc/{}/fd", server.process.id());
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let pinned = fs::read_dir(&fd_dir).unwrap().find_map(|entry| {
            match fs::read_link(entry.unwrap().path()) {
                Ok(target) => retired.contains(&target).then_some(target),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => panic!("reading daemon descriptor: {e}"),
            }
        });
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
