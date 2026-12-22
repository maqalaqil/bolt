//! A killed process can stay in the kernel, for example because of a dead
//! network mount. A debugger that does not collect it has the same effect for
//! the server. Everybody else must be served meanwhile.
use super::*;
use std::os::unix::process::CommandExt;

struct Debugger(Child);

impl Debugger {
    /// None if this machine does not let the tests attach to a container.
    fn attach(pid: i32) -> Option<Self> {
        // The debugger must never wait for children: a shell can collect a
        // killed process that it traces, and the server could then too.
        // spawn() returns after the exec, so the process is traced by then.
        let mut command = Command::new("sleep");
        command.arg("60");
        // SAFETY: one system call with plain arguments before exec.
        unsafe {
            command.pre_exec(move || match libc::ptrace(libc::PTRACE_SEIZE, pid, 0, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
        let debugger = command
            .spawn()
            .map_err(|error| {
                eprintln!("SKIPPED: cannot attach to process {pid}: {error}");
                assert!(env::var_os("CI").is_none(), "this test must not be skipped");
            })
            .ok()?;
        Some(Self(debugger))
    }
}

impl Drop for Debugger {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The slowest of many requests by other clients.
fn assert_responsive(server: &Server) {
    let mut worst = Duration::ZERO;
    let mut longest_pause = Duration::ZERO;
    for _ in 0..50 {
        let started = Instant::now();
        server.call("GET", "/version", 200);
        worst = worst.max(started.elapsed());
        // Keep the requests spaced apart. A delayed wakeup after a
        // completed response is not part of the response time.
        let pause = Instant::now();
        thread::sleep(Duration::from_millis(5));
        longest_pause = longest_pause.max(pause.elapsed());
    }
    assert!(
        worst < Duration::from_millis(200),
        "slowest /version response {worst:?}, longest 5 ms client pause {longest_pause:?}"
    );
}

fn pid(value: &Value) -> i32 {
    value.as_i64().filter(|pid| *pid > 1).unwrap() as i32
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_container_that_does_not_end_holds_up_nobody() {
    let server = Server::with_demo("held");
    let job = server.launch(&["/bin/sleep", "60"]);
    let state = server.call("GET", &format!("{job}/json"), 200);
    // As in Docker, starting a running container changes nothing.
    server.call("POST", &format!("{job}/start"), 304);
    let Some(debugger) = Debugger::attach(pid(&state["State"]["Pid"])) else {
        return;
    };
    let first = server.request("DELETE", &format!("{job}?force=1"), "");
    let second = server.request("DELETE", &format!("{job}?force=1"), "");
    assert_responsive(&server);
    // It still exists, and nothing new can start in it. Only while the
    // debugger holds it: say so if that one has gone.
    let mut reply = String::new();
    let mut held = server.request("GET", &format!("{job}/json"), "");
    held.read_to_string(&mut reply).unwrap();
    if !reply.starts_with("HTTP/1.1 200") {
        let mut debugger = debugger;
        let traced = pid(&state["State"]["Pid"]);
        let status = fs::read_to_string(format!("/proc/{traced}/status")).map(|s| {
            let wanted = |l: &&str| l.starts_with("TracerPid") || l.starts_with("State");
            s.lines().filter(wanted).collect::<Vec<_>>().join(", ")
        });
        panic!(
            "container gone: {reply}\ndebugger ended: {:?}, process {traced}: {status:?}",
            debugger.0.try_wait()
        );
    }
    server.call("POST", &format!("{job}/start"), 409);

    drop(debugger);
    read_reply(first, 204);
    read_reply(second, 204);
    server.call("GET", &format!("{job}/json"), 404);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_command_that_does_not_end_holds_up_nobody() {
    let server = Server::with_demo("held-exec");
    let job = server.launch(&["/bin/sleep", "60"]);
    let id = server.exec_create(&job, json!({"Cmd":["/bin/sleep","60"],"AttachStdout":true}));
    let client = server.exec_start(&id);
    let state = server.call("GET", &format!("{id}/json"), 200);
    let Some(debugger) = Debugger::attach(pid(&state["Pid"])) else {
        return;
    };
    // The server kills the command of a client that disconnects.
    drop(client);
    assert_responsive(&server);
    let state = server.call("GET", &format!("{id}/json"), 200);
    assert_eq!(state["Running"], true);

    drop(debugger);
    assert_eq!(server.exec_wait(&id)["ExitCode"], 137);
    server.call("DELETE", &format!("{job}?force=1"), 204);
}

/// `docker rm -f -v` deletes data long after the request then.
#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, Linux user namespaces and mount_setattr"]
fn only_the_unnamed_volumes_of_a_held_container_go_with_it() {
    let server = Server::with_demo("held-volumes");
    let volume = |target: &str| json!({"Type":"volume","Target":target});
    let named = |name: &str, target: &str| json!({"Type":"volume","Source":name,"Target":target});
    let start = |script: &str, mounts: Value| {
        let host = json!({"NetworkMode":"none","Mounts":mounts});
        let job = server.create(&["sh", "-ec", script], host);
        server.call("POST", &format!("{job}/start"), 204);
        job
    };
    let names = || -> Vec<String> {
        let list = server.call("GET", "/volumes", 200);
        let list = list["Volumes"].as_array().unwrap();
        let mut names: Vec<_> = list
            .iter()
            .map(|v| v["Name"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    let data = |name: &str| server.base.join("volumes").join(name).join("data");
    let wait = |done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    };

    let script = "for d in own shared named; do echo $d >/$d/data; done; exec sleep 60";
    let mounts = json!([
        volume("/own"),
        volume("/shared"),
        named("precious", "/named")
    ]);
    let job = start(script, mounts);
    let state = server.call("GET", &format!("{job}/json"), 200);
    let name = |target: &str| -> String {
        let mounts = state["Mounts"].as_array().unwrap();
        let mount = mounts.iter().find(|m| m["Destination"] == target).unwrap();
        mount["Name"].as_str().unwrap().to_owned()
    };
    let (own, shared) = (name("/own"), name("/shared"));
    let contains =
        |name: &str, text: &str| fs::read(data(name)).is_ok_and(|d| d == text.as_bytes());
    wait(&|| contains("precious", "named\n"));
    // Another container uses one of them by its name.
    let other = start("exec sleep 60", json!([named(&shared, "/old")]));
    // Unnamed volumes stay unless a client asks for them.
    let spared = start("exec sleep 60", json!([volume("/spared")]));
    let all = names();
    assert_eq!(all.len(), 4, "{all:?}");

    let pids = [&job, &spared].map(|job| {
        let state = server.call("GET", &format!("{job}/json"), 200);
        pid(&state["State"]["Pid"])
    });
    let debuggers = pids.map(Debugger::attach);
    if debuggers.iter().any(Option::is_none) {
        return;
    }
    let first = server.request("DELETE", &format!("{job}?force=1"), "");
    let second = server.request("DELETE", &format!("{job}?force=1&v=1"), "");
    let third = server.request("DELETE", &format!("{spared}?force=1"), "");
    // Far longer than the server waits for a killed process.
    assert_responsive(&server);
    assert_eq!(names(), all);
    assert!(contains(&own, "own\n") && contains(&shared, "shared\n"));

    drop(debuggers);
    for client in [first, second, third] {
        read_reply(client, 204);
    }
    let mut left = all;
    left.retain(|name| *name != own);
    assert_eq!(names(), left);
    wait(&|| !server.base.join("volumes").join(&own).exists());
    assert!(contains(&shared, "shared\n") && contains("precious", "named\n"));
    server.call("DELETE", &format!("{other}?force=1&v=1"), 204);
    assert_eq!(names(), left);
    assert!(contains(&shared, "shared\n"));
}
