//! A primary process may start after its client subscribes. Exercise the real
//! HTTP upgrade, kernel pipes, terminals and CLI instead of a mock transport.
use super::{demux, docker_command, read_reply, tty, Server};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::Shutdown,
    process::Stdio,
    thread,
    time::Duration,
};

#[test]
#[ignore = "requires Linux rootless namespaces and BOLT_TEST_ROOTFS"]
fn full_duplex_binary_stdin_preserves_final_output_after_eof() {
    let mut server = Server::with_demo("duplex");
    let job = server.create_body(&json!({
        "Image":"demo","Cmd":["sh","-ec","head -c 131072 /dev/zero; cat; echo eof >&2; exit 17"],
        "HostConfig":{"NetworkMode":"none"},"OpenStdin":true,"AttachStdin":true,"StdinOnce":true
    }));
    let path = format!("{job}/attach?stream=1&stdin=1&stdout=1&stderr=1");
    let mut socket = server.upgrade(&path, "", 101);
    drop(server.upgrade(&path, "", 400));
    let mut input = socket.try_clone().unwrap();
    let payload = (0..=255u8).cycle().take(384 * 1024).collect::<Vec<_>>();
    let mut raw = vec![];
    thread::scope(|scope| {
        scope.spawn(|| {
            input.write_all(&payload).unwrap();
            input.shutdown(Shutdown::Write).unwrap();
        });
        server.call("POST", &format!("{job}/start"), 204);
        socket.read_to_end(&mut raw).unwrap();
    });
    let [out, err] = demux(&raw);
    assert_eq!(out.len(), 131072 + payload.len());
    assert!(out[..131072].iter().all(|&byte| byte == 0));
    assert!(out[131072..] == payload);
    assert_eq!(err, b"eof\n");
    assert_eq!(
        server.call("POST", &format!("{job}/wait"), 200)["StatusCode"],
        17
    );
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn exec_works_as_soon_as_start_returns() {
    let mut server = Server::with_demo("early-exec");
    for _ in 0..50 {
        let job = server.launch(&["/bin/sleep", "60"]);
        server.exec_create(&job, json!({"Cmd":["/bin/true"]}));
        server.call("DELETE", &format!("{job}?force=1"), 204);
        // One that never runs is refused instead of waiting forever.
        let job = server.launch(&["/no/such/program"]);
        let request = server.request("POST", &format!("{job}/exec"), r#"{"Cmd":["/bin/true"]}"#);
        read_reply(request, 409);
        server.call("DELETE", &format!("{job}?force=1"), 204);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and Linux user namespaces"]
fn a_container_waits_for_a_slow_attached_client() {
    const SIZE: usize = 8 << 20;
    let mut server = Server::with_demo("slow-attach");
    let script = format!("head -c {SIZE} /dev/zero; echo end >&2; exit 7");
    for tty in [false, true] {
        let job = server.create_body(&json!({
            "Image":"demo","Cmd":["sh","-c",script],"Tty":tty,"HostConfig":{"NetworkMode":"none"}
        }));
        let path = format!("{job}/attach?stream=1&stdout=1&stderr={}", u8::from(!tty));
        let mut slow = server.upgrade(&path, "", 101);
        server.call("POST", &format!("{job}/start"), 204);
        thread::sleep(Duration::from_millis(400));
        let info = server.call("GET", &format!("{job}/json"), 200);
        assert_eq!(info["State"]["Status"], "running", "it must wait");
        // Other containers go on in the meantime.
        let other = server.create(&["sh", "-c", "echo other"], json!({"NetworkMode":"none"}));
        server.call("POST", &format!("{other}/start"), 204);
        server.call("POST", &format!("{other}/wait"), 200);
        assert_eq!(server.logs(&other, "stdout=1", false)[0], b"other\n");
        let mut raw = Vec::new();
        slow.read_to_end(&mut raw).unwrap();
        if tty {
            assert!(raw.ends_with(b"end\r\n"));
            assert_eq!(raw.iter().filter(|&&byte| byte == 0).count(), SIZE);
        } else {
            let [out, err] = demux(&raw);
            assert_eq!((out.len(), err.as_slice()), (SIZE, &b"end\n"[..]));
        }
        let exit = server.call("POST", &format!("{job}/wait"), 200);
        assert_eq!(exit["StatusCode"], 7);
    }
    // A client that goes away releases the container.
    let job = server.create(&["sh", "-c", &script], json!({"NetworkMode":"none"}));
    let lost = server.upgrade(&format!("{job}/attach?stream=1&stdout=1"), "", 101);
    server.call("POST", &format!("{job}/start"), 204);
    thread::sleep(Duration::from_millis(200));
    drop(lost);
    let exit = server.call("POST", &format!("{job}/wait"), 200);
    assert_eq!(exit["StatusCode"], 7);
    server.shutdown();
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn primary_tty_detach_reattach_resize_and_raw_logs() {
    let mut server = Server::with_demo("primary-tty");
    for mut body in [
        json!({"Image":"demo","Cmd":["true"],"Tty":1}),
        json!({"Image":"demo","Cmd":["true"],"StdinOnce":true}),
        json!({"Image":"demo","Cmd":["true"],"AttachStdin":true}),
        json!({"Image":"demo","Cmd":["true"],"Tty":true,"HostConfig":{"ConsoleSize":[0,90]}}),
        json!({"Image":"demo","Cmd":["true"],"HostConfig":{"ConsoleSize":[24]}}),
    ] {
        body["HostConfig"]["NetworkMode"] = json!("none");
        read_reply(
            server.request("POST", "/containers/create", &body.to_string()),
            400,
        );
    }
    let job = server.create_body(&json!({
        "Image":"demo","Cmd":["sh","-ec",r#"
            test -t 0 && test -t 1 && test -t 2 || exit 71
            stty -echo
            echo "ready $(stty size)" > /dev/tty
            IFS= read -r value
            printf '%s %s' "$value" "$(stty size)" >&2
        "#],
        "HostConfig":{"NetworkMode":"none","ConsoleSize":[33,96]},"OpenStdin":true,"Tty":true
    }));
    let path = format!("{job}/attach?stream=1&stdin=1&stdout=1&stderr=1");
    let resize = format!("{job}/resize?h=41&w=105");
    server.call("POST", &resize, 409);
    let mut first = server.upgrade(&path, "", 101);
    server.call("POST", &format!("{job}/start"), 204);
    let mut ready = [0; b"ready 33 96\r\n".len()];
    first.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"ready 33 96\r\n");
    first.write_all(b"\x10\x11").unwrap();
    assert_eq!(first.read(&mut ready).unwrap(), 0);
    let mut second = server.upgrade(&path, "", 101);
    server.call("POST", &format!("{job}/resize?h=0&w=40"), 400);
    server.call("POST", &resize, 200);
    let details = server.call("GET", &format!("{job}/json"), 200);
    assert_eq!(details["Config"]["Tty"], true);
    assert_eq!(details["Config"]["OpenStdin"], true);
    assert_eq!(details["HostConfig"]["ConsoleSize"], json!([41, 105]));
    second.write_all(b"hello\r").unwrap();
    let mut rest = String::new();
    second.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "hello 41 105");
    server.call("POST", &resize, 409);
    let mut logs = server.request("GET", &format!("{job}/logs?stdout=1&stderr=1"), "");
    let mut text = String::new();
    logs.read_to_string(&mut text).unwrap();
    assert!(
        text.contains("application/vnd.docker.raw-stream")
            && text.ends_with("\r\n\r\nready 33 96\r\nhello 41 105"),
        "{text:?}"
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn docker_run_piped_and_interactive() {
    let mut server = Server::with_demo("docker-stdin");
    let args = ["run", "--rm", "--pull", "never", "--network", "none"];
    let Some(mut pipe) = docker_command(&server, &args) else {
        return;
    };
    let mut client = tty::Client(
        pipe.args(["-i", "demo", "sh", "-ec", "cat; echo eof >&2; exit 19"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let data = b"binary\0\x10\x11\xff\n";
    client.0.stdin.take().unwrap().write_all(data).unwrap();
    let status = client.wait().expect("docker run -i stalled");
    let mut err = String::new();
    client
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert_eq!(status.code(), Some(19), "{err}");
    assert_eq!(err, "eof\n");
    let mut out = vec![];
    client
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, data);
    let mut tty_only = docker_command(&server, &args).unwrap();
    tty_only
        .args([
            "-t",
            "demo",
            "sh",
            "-ec",
            "test -t 0 && test -t 1 && test -t 2 || exit 77; printf out; printf err >&2",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut client = tty::Client(tty_only.spawn().unwrap());
    let status = client.wait().expect("docker run -t stalled");
    let mut err = String::new();
    client
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert_eq!(status.code(), Some(0), "{err}");
    assert_eq!(err, "");
    let mut out = vec![];
    client
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, b"outerr");

    let mut cmd = docker_command(&server, &args).unwrap();
    cmd.args([
        "-it",
        "demo",
        "sh",
        "-ec",
        r#"
        stty -echo
        for i in $(seq 1 80); do
            test "$(stty size)" = "37 101" && break
            sleep .05
        done
        echo "ready $(stty size)" > /dev/tty
        IFS= read -r value
        echo "got <$value>"
        for i in $(seq 1 80); do
            if test "$(stty size)" = "42 113"; then echo resized; exit 37; fi
            sleep .05
        done
        exit 72
    "#,
    ]);
    let (mut master, slave) = tty::pty();
    let before = tty::attributes(&slave);
    let mut client = tty::Client::interactive(&mut cmd, &slave);
    tty::read_until(&mut master, "ready 37 101");
    tty::resize(&master, 42, 113);
    master.write_all(b"hello there\r").unwrap();
    let result = tty::read_until(&mut master, "resized");
    assert!(result.contains("got <hello there>"), "{result:?}");
    assert_eq!(
        client.wait().expect("docker run -it stalled").code(),
        Some(37)
    );
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);
    server.shutdown();
}

#[test]
#[ignore = "requires Linux rootless namespaces and BOLT_TEST_ROOTFS"]
fn reusable_pipe_keeps_input_open_between_writers() {
    let mut server = Server::with_demo("stdin-again");
    let job = server.create_body(&json!({
        "Image":"demo","Cmd":["sh","-ec","read a; echo ready; read b; echo $a-$b"],
        "HostConfig":{"NetworkMode":"none"},"OpenStdin":true, "StdinOnce":false
    }));
    let path = format!("{job}/attach?stream=1&stdin=1&stdout=1");
    let mut first = server.upgrade(&path, "", 101);
    first.write_all(b"one\n").unwrap();
    first.shutdown(Shutdown::Write).unwrap();
    server.call("POST", &format!("{job}/start"), 204);
    let mut ready = [0; 14];
    first.read_exact(&mut ready).unwrap();
    assert_eq!(demux(&ready), [b"ready\n".to_vec(), vec![]]);
    // A second writer can send data even while the first reader stays attached.
    let mut second = server.upgrade(&path, "", 101);
    second.write_all(b"two\n").unwrap();
    for mut stream in [first, second] {
        let mut raw = vec![];
        stream.read_to_end(&mut raw).unwrap();
        assert_eq!(demux(&raw), [b"one-two\n".to_vec(), vec![]]);
    }
    server.shutdown();
}

#[test]
#[ignore = "requires Docker CLI, Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn docker_detach_and_reconnect_to_live_shell() {
    use std::time::{Duration, Instant};
    let mut server = Server::with_demo("detach-tty");
    let Some(mut cmd) = docker_command(
        &server,
        &[
            "run",
            "--rm",
            "-it",
            "--name",
            "demo-shell",
            "--pull",
            "never",
            "--network",
            "none",
            "demo",
            "sh",
            "-ec",
            "stty -echo; echo ready; read msg; echo got-$msg",
        ],
    ) else {
        return;
    };
    let (mut master, slave) = tty::pty();
    let before = tty::attributes(&slave);
    let mut run = tty::Client::interactive(&mut cmd, &slave);
    tty::read_until(&mut master, "ready");
    master.write_all(b"\x10\x11").unwrap();
    assert_eq!(run.wait().expect("detach stalled").code(), Some(0));
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);
    assert_eq!(
        server.call("GET", "/containers/demo-shell/json", 200)["State"]["Running"],
        true
    );
    let mut cmd = docker_command(&server, &["attach", "demo-shell"]).unwrap();
    let mut attach = tty::Client::interactive(&mut cmd, &slave);
    // Wait for the second client to enter raw mode before sending keystrokes.
    let deadline = Instant::now() + super::TIMEOUT;
    while tty::attributes(&slave).c_lflag & libc::ICANON != 0 {
        assert!(Instant::now() < deadline, "attach stalled");
        thread::sleep(Duration::from_millis(10));
    }
    master.write_all(b"again\r").unwrap();
    tty::read_until(&mut master, "got-again");
    assert_eq!(
        attach.wait().expect("reattached shell stalled").code(),
        Some(0)
    );
    assert_eq!(tty::attributes(&slave).c_lflag, before.c_lflag);
    server.shutdown();
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn terminal_eof_delivers_a_literal_pending_detach_prefix() {
    let mut server = Server::with_demo("tty-eof");
    let job = server.create_body(&json!({
        "Image":"demo", "OpenStdin":true, "Tty":true,
        "HostConfig":{"NetworkMode":"none"},
        "Cmd":["sh","-ec","stty raw -echo; printf ready >/dev/tty; head -c 1"]
    }));
    let mut socket = server.upgrade(&format!("{job}/attach?stream=1&stdin=1&stdout=1"), "", 101);
    server.call("POST", &format!("{job}/start"), 204);
    let mut ready = [0; 5];
    socket.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"ready");
    socket.write_all(&[0x10]).unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    let mut out = vec![];
    socket.read_to_end(&mut out).unwrap();
    assert_eq!(out, [0x10]);

    let plain = server.launch(&[
        "sh",
        "-c",
        "test -c /dev/tty && ! (exec </dev/tty) 2>/dev/null",
    ]);
    assert_eq!(
        server.call("POST", &format!("{plain}/wait"), 200)["StatusCode"],
        0
    );
    server.shutdown();
}

#[test]
#[ignore = "requires Linux rootless namespaces and BOLT_TEST_ROOTFS"]
fn attach_with_logs_replays_kept_output() {
    let mut server = Server::with_demo("attach-logs");
    // docker-py's attach(stream=False, logs=True) after the container ended.
    let ended = server.launch(&["/bin/sh", "-ec", "echo hello; echo oops >&2"]);
    server.call("POST", &format!("{ended}/wait"), 200);
    for (query, expected) in [
        (
            "logs=1&stdout=1&stderr=1&stream=0",
            [&b"hello\n"[..], b"oops\n"],
        ),
        ("logs=1&stdout=1&stream=1", [b"hello\n", b""]),
    ] {
        let mut raw = vec![];
        let path = format!("{ended}/attach?{query}");
        server
            .upgrade(&path, "", 101)
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(demux(&raw), expected.map(<[u8]>::to_vec), "{query}");
    }
    server.upgrade(&format!("{ended}/attach?stdout=1&stream=1"), "", 409);
    server.upgrade(&format!("{ended}/attach?stdout=1"), "", 400);
    // While it runs: what was kept, then what follows, each byte once.
    let job = server.launch(&["/bin/sh", "-ec", "echo early; sleep 60"]);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while server.logs(&job, "stdout=1", false)[0].is_empty() {
        assert!(std::time::Instant::now() < deadline, "no early output");
        thread::sleep(Duration::from_millis(10));
    }
    let mut live = server.upgrade(&format!("{job}/attach?logs=1&stream=1&stdout=1"), "", 101);
    let mut head = [0; 8 + 6];
    live.read_exact(&mut head).unwrap();
    assert_eq!(demux(&head), [b"early\n".to_vec(), vec![]]);
    server.call("DELETE", &format!("{job}?force=1"), 204);
    server.shutdown();
}

#[test]
#[ignore = "requires Linux devpts, rootless namespaces and BOLT_TEST_ROOTFS"]
fn detach_keys_close_the_attachment_and_leave_the_command_running() {
    let mut server = Server::with_demo("detach-keys");
    let job = server.create_body(&json!({
        "Image":"demo","Cmd":["cat"],"Tty":true,"OpenStdin":true,
        "HostConfig":{"NetworkMode":"none"}
    }));
    server.call("POST", &format!("{job}/start"), 204);
    let closed = |mut socket: std::os::unix::net::UnixStream, keys: &[u8]| {
        socket.write_all(keys).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut rest = vec![];
        socket.read_to_end(&mut rest).unwrap();
    };
    // The client's own sequence; Ctrl-P Ctrl-Q alone no longer detaches.
    let path = format!("{job}/attach?stream=1&stdin=1&stdout=1&detachKeys=ctrl-x");
    closed(server.upgrade(&path, "", 101), b"\x10\x11\x18");
    // The default on a terminal.
    let path = format!("{job}/attach?stream=1&stdin=1&stdout=1");
    closed(server.upgrade(&path, "", 101), b"\x10\x11");
    server.upgrade(
        &format!("{job}/attach?stream=1&stdout=1&detachKeys=ctrl-x"),
        "",
        400,
    );
    server.upgrade(
        &format!("{job}/attach?stream=1&stdin=1&detachKeys=ctrl-1"),
        "",
        400,
    );
    // Execs too, with the Python SDK's spelling of the field.
    let exec = server.exec_create(
        &job,
        json!({"Cmd":["cat"],"AttachStdin":true,
        "AttachStdout":true,"Tty":true,"detachKeys":"ctrl-p"}),
    );
    let start = format!("{exec}/start");
    closed(
        server.upgrade(&start, r#"{"Detach":false,"Tty":true}"#, 101),
        b"\x10",
    );
    assert_eq!(
        server.call("GET", &format!("{exec}/json"), 200)["Running"],
        true
    );
    assert_eq!(
        server.call("GET", &format!("{job}/json"), 200)["State"]["Running"],
        true
    );
    // A detached start answers without a body, as in Docker.
    let quiet = server.exec_create(&job, json!({"Cmd":["true"]}));
    let reply = read_reply(
        server.request("POST", &format!("{quiet}/start"), r#"{"Detach":true}"#),
        200,
    );
    assert!(reply.is_null());
    server.call("DELETE", &format!("{job}?force=1"), 204);
    server.shutdown();
}
