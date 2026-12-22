//! Build images through Docker's classic endpoint. The lifecycle tests need
//! BOLT_TEST_ROOTFS and, like `native_build`, subordinate user IDs.
use super::{docker, docker_command, read_reply, Server};
use serde_json::Value;
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

#[path = "../common/ssh.rs"]
#[allow(dead_code)]
mod ssh;

/// Containers and images belong to mapped users, so only the mapped root can
/// remove them.
struct Builder(Server);

impl Builder {
    fn new(name: &str) -> Option<Self> {
        if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
            eprintln!("skipping, set BOLT_TEST_USERMAP=1 on a host with subordinate IDs");
            return None;
        }
        Some(Self(Server::with_demo(name)))
    }

    fn bolt(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &self.0.base)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Nothing of an uploaded context may stay behind.
    /// Uploads that are still there, without those kept for the next build.
    fn contexts(&self) -> usize {
        fs::read_dir(self.0.base.join("build/contexts")).map_or(0, |names| {
            names
                .filter(|name| {
                    let name = name.as_ref().unwrap().file_name();
                    !name.to_string_lossy().starts_with("kept-")
                })
                .count()
        })
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        let _ = self.0.process.kill();
        let _ = self.0.process.wait();
        let _ = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", &self.0.base)
            .args(["unshare", "rm", "-rf"])
            .arg(&self.0.base)
            .output();
    }
}

fn context(files: &[(&str, &str)]) -> Vec<u8> {
    let mut archive = tar::Builder::new(Vec::new());
    for (name, text) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o640);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(text.len() as u64);
        archive
            .append_data(&mut header, name, text.as_bytes())
            .unwrap();
    }
    archive.into_inner().unwrap()
}

fn post(server: &Server, query: &str, body: &[u8]) -> UnixStream {
    let mut stream = server.connect();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    write!(
        stream,
        "POST /v1.44/build?{query} HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-tar\r\n\
         Content-Length: {}\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    stream
}

/// The messages of a successful answer.
fn messages(mut stream: UnixStream) -> Vec<Value> {
    let mut data = String::new();
    stream.read_to_string(&mut data).unwrap();
    assert!(data.starts_with("HTTP/1.1 200 OK\r\n"), "{data}");
    assert!(data.ends_with("0\r\n\r\n"), "{data}");
    data.lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn text(messages: &[Value]) -> String {
    messages
        .iter()
        .filter_map(|message| message["stream"].as_str())
        .collect()
}

#[test]
fn invalid_requests_are_refused_before_anything_is_built() {
    let mut server = Server::start("build-bad");
    for query in [
        "version=2",
        "memory=1000000",
        "networkmode=host",
        "t=Not%20A%20Name",
        "buildargs=%5B%5D",
        "unknown=1",
    ] {
        let reply = read_reply(post(&server, query, b""), 400);
        assert!(reply["message"].is_string(), "{query}");
    }
    assert!(!server.base.join("build/contexts").exists());
    server.shutdown();
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn uploaded_contexts_become_images() {
    let Some(builder) = Builder::new("build") else {
        return;
    };
    let server = &builder.0;
    let files = [
        (
            "Dockerfile",
            "FROM demo\nARG V=none\nCOPY a /a\nRUN echo \"$V\" > /v; echo hello\nCMD [\"cat\",\"/v\"]\n",
        ),
        ("a", "one"),
    ];
    let body = context(&files);
    let query = "t=built%3A1&t=built%3A2&networkmode=none&buildargs=%7B%22V%22%3A%22seven%22%7D";
    let first = messages(post(server, query, &body));
    let output = text(&first);
    assert!(output.contains("hello\n"), "{output}");
    assert!(output.ends_with("Successfully tagged built:1\nSuccessfully tagged built:2\n"));
    let id = first
        .iter()
        .find_map(|message| message["aux"]["ID"].as_str())
        .unwrap()
        .to_owned();
    for tag in ["built:1", "built:2"] {
        let image = server.call("GET", &format!("/images/{tag}/json"), 200);
        assert_eq!(image["Id"], id.as_str());
        assert!(image["Size"].as_u64().unwrap() > 0);
    }
    let script = "cat /v /a; stat -c ' %a %u' /a";
    assert_eq!(
        builder.bolt(&["run", "built:1", "/bin/sh", "-c", script]),
        "seven\none 640 0\n"
    );

    // The same context in gzip, which also proves the cache. A quiet build
    // says nothing but the image.
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&body).unwrap();
    let again = messages(post(
        server,
        &format!("{query}&q=1"),
        &gzip.finish().unwrap(),
    ));
    assert_eq!(text(&again), format!("{id}\n"));

    // A failed command is reported in the stream, as Docker does.
    let body = context(&[("Dockerfile", "FROM demo\nRUN echo before; exit 3\n")]);
    let failed = messages(post(server, "t=broken&networkmode=none", &body));
    assert!(text(&failed).contains("before\n"));
    let error = failed.last().unwrap();
    assert!(error["error"].as_str().unwrap().contains('3'), "{error}");
    assert_eq!(error["error"], error["errorDetail"]["message"]);
    server.call("GET", "/images/broken/json", 404);

    // Without a Dockerfile, and with a body that is no archive.
    read_reply(post(server, "", &context(&[("a", "")])), 400);
    read_reply(post(server, "", &[7; 2048]), 400);
    assert_eq!(builder.contexts(), 0);
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn large_contexts_arrive_in_pieces() {
    let Some(builder) = Builder::new("build-large") else {
        return;
    };
    let server = &builder.0;
    let large = "0123456789abcdef".repeat(1 << 16);
    let body = context(&[
        ("Dockerfile", "FROM demo\nCOPY large /\n"),
        ("large", &large),
    ]);
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    gzip.write_all(&body).unwrap();
    for (tag, body) in [("plain", body), ("gzip", gzip.finish().unwrap())] {
        let mut stream = server.connect();
        let limit = Some(Duration::from_secs(60));
        stream.set_read_timeout(limit).unwrap();
        write!(
            stream,
            "POST /v1.44/build?t={tag}&networkmode=none HTTP/1.1\r\nHost: x\r\n\
             Transfer-Encoding: chunked\r\n\r\n"
        )
        .unwrap();
        for part in body.chunks(300_000) {
            write!(stream, "{:x}\r\n", part.len()).unwrap();
            stream.write_all(part).unwrap();
            stream.write_all(b"\r\n").unwrap();
        }
        // The archive is complete before the request is.
        std::thread::sleep(Duration::from_millis(300));
        stream.write_all(b"0\r\n\r\n").unwrap();
        let seen = messages(stream);
        assert!(text(&seen).contains("Successfully built"), "{seen:?}");
        assert_eq!(
            builder.bolt(&["run", tag, "/bin/sh", "-c", "wc -c < /large"]),
            "1048576\n"
        );
    }
    assert_eq!(builder.contexts(), 0);
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn a_client_that_leaves_stops_its_build() {
    let Some(builder) = Builder::new("build-cancel") else {
        return;
    };
    let body = context(&[("Dockerfile", "FROM demo\nRUN echo started; sleep 300\n")]);
    let mut stream = post(&builder.0, "t=late&networkmode=none", &body);
    let mut seen = Vec::new();
    while !seen.windows(9).any(|part| part == b"started\\n") {
        let mut part = [0; 512];
        let count = stream.read(&mut part).unwrap();
        assert!(count > 0, "{}", String::from_utf8_lossy(&seen));
        seen.extend_from_slice(&part[..count]);
    }
    assert_eq!(builder.contexts(), 1);
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(10);
    while builder.contexts() != 0 {
        assert!(Instant::now() < deadline, "the build is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
    builder.0.call("GET", "/images/late/json", 404);
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn a_client_that_leaves_stops_its_download() {
    let Some(builder) = Builder::new("build-download") else {
        return;
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let query = format!("t=late&remote=http%3A%2F%2F127.0.0.1%3A{port}%2Fc.tar");
    let stream = post(&builder.0, &query, b"");
    // This server accepts the request and never answers it.
    let (mut download, _) = listener.accept().unwrap();
    let limit = Duration::from_secs(10);
    download.set_read_timeout(Some(limit)).unwrap();
    let mut part = [0; 4096];
    assert!(download.read(&mut part).unwrap() > 0);
    drop(stream);
    while download.read(&mut part).unwrap() > 0 {}
    let deadline = Instant::now() + limit;
    while builder.contexts() != 0 {
        assert!(Instant::now() < deadline, "the context is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs the Docker CLI, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn the_docker_command_builds_without_buildkit() {
    let Some(builder) = Builder::new("build-cli") else {
        return;
    };
    let server = &builder.0;
    if docker_command(server, &[]).is_none() {
        return;
    }
    let project = server.base.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("Dockerfile"), "FROM demo\nCOPY . /all\n").unwrap();
    fs::write(project.join(".dockerignore"), "skip\n").unwrap();
    fs::write(project.join("skip"), "").unwrap();
    fs::write(project.join("kept"), "").unwrap();
    let output = docker_command(server, &["build", "-t", "cli:1", project.to_str().unwrap()])
        .unwrap()
        .env("DOCKER_BUILDKIT", "0")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let listing = docker(
        server,
        &["run", "--rm", "--network=none", "cli:1", "ls", "/all"],
    );
    assert_eq!(listing, "Dockerfile\nkept\n");
}

#[test]
#[ignore = "requires Docker CLI with Buildx, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn buildx_lists_targets_without_executing_stages() {
    let Some(builder) = Builder::new("buildx-targets") else {
        return;
    };
    let server = &builder.0;
    let Some(mut cli) = docker_command(server, &["buildx", "build", "--help"]) else {
        return;
    };
    let help = cli.output().unwrap();
    if !String::from_utf8_lossy(&help.stdout).contains("--call") {
        eprintln!("skipping, Buildx --call is unavailable");
        return;
    }
    let project = server.base.join("list-targets");
    fs::create_dir(&project).unwrap();
    // No image can be built successfully. Listing stages still must work.
    fs::write(project.join("Dockerfile"),
        "# tools Compile helpers\nFROM scratch AS tools\nRUN false\n\
         # app Ship binaries\nFROM tools AS app\nRUN --mount=type=secret,id=missing,required=true false\n",
    ).unwrap();
    let output = docker_command(server, &["buildx", "build", "--call=targets"])
        .unwrap()
        .arg(&project)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let list = String::from_utf8(output.stdout).unwrap();
    assert!(
        list.contains("tools") && list.contains("Compile helpers"),
        "{list}"
    );
    assert!(
        list.contains("app (default)") && list.contains("Ship binaries"),
        "{list}"
    );
    assert_eq!(builder.contexts(), 0);

    // The default target is deliberately different. Collect inherited inputs
    // without requesting credentials, uploading the context or running a step.
    fs::write(project.join("Dockerfile"),
        "FROM scratch AS tools\n# FORMAT Archive format\nARG FORMAT=tgz\nRUN false\n\
         # app Ship binaries\nFROM tools AS app\nRUN --mount=type=secret,id=missing,required=true false\n\
         RUN --mount=type=ssh,id=builder,required=true false\n\
         FROM scratch AS extra\nARG UNRELATED=no\n",
    ).unwrap();
    let output = docker_command(
        server,
        &[
            "buildx",
            "build",
            "--call=outline",
            "--target",
            "app",
            "--build-arg",
            "FORMAT=zip",
        ],
    )
    .unwrap()
    .arg(&project)
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let outline = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "Ship binaries",
        "FORMAT",
        "zip",
        "Archive format",
        "missing",
        "true",
    ] {
        assert!(outline.contains(expected), "{expected}: {outline}");
    }
    assert!(!outline.contains("UNRELATED"), "{outline}");

    // The CLI renders the table itself. Also check the JSON that automation
    // consumes, without relying on the terminal's column spacing.
    let output = docker_command(
        server,
        &[
            "buildx",
            "build",
            "--call=outline,format=json",
            "--target",
            "app",
        ],
    )
    .unwrap()
    .arg(&project)
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["name"], "app");
    assert_eq!(result["args"].as_array().unwrap().len(), 1);
    assert_eq!(result["args"][0]["name"], "FORMAT");
    assert_eq!(result["args"][0]["value"], "tgz");
    assert_eq!(result["secrets"][0]["name"], "missing");
    assert_eq!(result["secrets"][0]["required"], true);
    assert_eq!(result["ssh"][0]["name"], "builder");
    assert_eq!(result["ssh"][0]["required"], true);
    assert!(result.get("sources").is_none());
    assert_eq!(builder.contexts(), 0);
}

#[test]
#[ignore = "needs the Docker CLI with Buildx, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn the_docker_command_builds_through_its_session() {
    let Some(builder) = Builder::new("buildx") else {
        return;
    };
    let server = &builder.0;
    let available = docker_command(server, &["buildx", "version"])
        .is_some_and(|mut command| command.output().unwrap().status.success());
    if !available {
        eprintln!("skipping, there is no Docker CLI with Buildx");
        return;
    }
    let project = server.base.join("project");
    fs::create_dir_all(project.join("sub/empty")).unwrap();
    let write = |name: &str, text: &str| fs::write(project.join(name), text).unwrap();
    write(
        "Dockerfile",
        "FROM demo\nARG V=none\nCOPY . /all\n\
         RUN --mount=type=secret,id=key echo \"$V $(wc -c < /run/secrets/key)\" | tee /v\n",
    );
    write(
        ".dockerignore",
        "# no logs\n/skip\n**/*.log\n!sub/kept.log\n",
    );
    write("skip", "");
    write("a.log", "");
    write("sub/kept.log", "kept");
    write("key", "12345");
    // Larger than one message and one flow control window.
    let large = "0123456789abcdef".repeat(1 << 20);
    write("large", &large);
    let build = |extra: &[&str]| {
        let key = format!("id=key,src={}", project.join("key").display());
        let mut args = vec!["build", "--progress=plain", "-t", "x:1", "--secret", &key];
        args.extend(extra);
        args.push(project.to_str().unwrap());
        let mut command = docker_command(server, &args).unwrap();
        let output = command.env("DOCKER_BUILDKIT", "1").output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.success(), text)
    };
    let (worked, text) = build(&["--build-arg", "V=seven"]);
    assert!(worked, "{text}");
    assert!(text.contains("seven 5"), "{text}");
    let script = "cat /v /all/sub/kept.log; echo; find /all | sort; sha256sum < /all/large";
    let seen = builder.bolt(&["run", "x:1", "/bin/sh", "-c", script]);
    let digest = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&large))
    };
    assert_eq!(
        seen,
        format!(
            "seven 5\nkept\n/all\n/all/.dockerignore\n/all/Dockerfile\n/all/key\n/all/large\n\
             /all/sub\n/all/sub/empty\n/all/sub/kept.log\n{digest}  -\n"
        )
    );
    let (worked, text) = build(&["--build-arg", "V=seven"]);
    assert!(worked && text.contains("CACHED"), "{text}");

    // Only changes are sent again. The result is the same as that of a new
    // context.
    write("sub/kept.log", "changed");
    write("sub/empty/new", "new");
    fs::remove_file(project.join("large")).unwrap();
    fs::create_dir(project.join("large")).unwrap();
    write("large/inside", "");
    write("key", "123456");
    let (worked, text) = build(&[]);
    assert!(worked && text.contains("none 6"), "{text}");
    let script = "cat /all/sub/kept.log; echo; find /all | sort";
    assert_eq!(
        builder.bolt(&["run", "x:1", "/bin/sh", "-c", script]),
        "changed\n/all\n/all/.dockerignore\n/all/Dockerfile\n/all/key\n/all/large\n\
         /all/large/inside\n/all/sub\n/all/sub/empty\n/all/sub/empty/new\n/all/sub/kept.log\n"
    );

    // A secret's value is not in the cache key. Changing its length makes
    // it possible to see which stage actually ran, without checking logs.
    write(
        "Dockerfile",
        "FROM demo AS base\n\
         RUN --mount=type=secret,id=key echo $(wc -c < /run/secrets/key) > /first\n\
         FROM base AS package\n\
         RUN --mount=type=secret,id=key echo $(wc -c < /run/secrets/key) > /second\n",
    );
    let lengths = || builder.bolt(&["run", "x:1", "/bin/cat", "/first", "/second"]);
    write("key", "123");
    let (worked, text) = build(&[]);
    assert!(worked, "{text}");
    assert_eq!(lengths(), "3\n3\n");
    write("key", "1234");
    let (worked, text) = build(&["--no-cache-filter", "PACKAGE"]);
    assert!(worked, "{text}");
    assert_eq!(lengths(), "3\n4\n");
    let (worked, text) = build(&["--no-cache-filter", "base,package"]);
    assert!(worked, "{text}");
    assert_eq!(lengths(), "4\n4\n");

    // An extra context, a host name and an agent without keys.
    let docs = server.base.join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join(".dockerignore"), "b\n").unwrap();
    fs::write(docs.join("a"), "from docs").unwrap();
    fs::write(docs.join("b"), "").unwrap();
    let agent = server.base.join("agent");
    let listener = std::os::unix::net::UnixListener::bind(&agent).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 5];
            while stream.read_exact(&mut request).is_ok() {
                // An empty list of keys. Buildx reads the answer itself and
                // would turn anything else into a failure of five bytes.
                stream.write_all(b"\0\0\0\x05\x0c\0\0\0\0").unwrap();
            }
        }
    });
    write(
        "Dockerfile",
        "FROM demo\nCOPY --from=docs / /docs\nRUN grep lan /etc/hosts > /seen\n\
         RUN --mount=type=ssh test -S \"$SSH_AUTH_SOCK\"; \\\n\
           (printf '\\0\\0\\0\\1\\13'; sleep 1) | nc local:$SSH_AUTH_SOCK | wc -c >> /seen\n",
    );
    let context = format!("docs={}", docs.display());
    let key = format!("default={}", agent.display());
    let options = [
        "--build-context",
        &context,
        "--add-host=db.lan:10.1.2.3",
        "--ssh",
        &key,
    ];
    let (worked, text) = build(&options);
    assert!(worked, "{text}");
    let script = "cat /seen; echo; ls -A /docs; cat /docs/a";
    assert_eq!(
        builder.bolt(&["run", "x:1", "/bin/sh", "-c", script]),
        "10.1.2.3\tdb.lan\n9\n\n.dockerignore\na\nfrom docs"
    );
    let (worked, text) = build(&options);
    assert!(worked && text.matches("CACHED").count() >= 3, "{text}");

    // The same command with its context on standard input.
    let pipe = |extra: &[&str], input: &[u8]| {
        let args = [&["build", "--progress=plain", "-t", "x:1"], extra, &["-"]].concat();
        let mut command = docker_command(server, &args).unwrap();
        let piped = std::process::Stdio::piped;
        command.env("DOCKER_BUILDKIT", "1").stdin(piped());
        let mut child = command.stderr(piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{text}");
    };
    let archive = self::context(&[
        ("sub/Dockerfile", "FROM demo\nCOPY . /piped\n"),
        ("sub/Dockerfile.dockerignore", "sub\nno\n"),
        ("yes", "piped"),
        ("no", ""),
    ]);
    pipe(&["-f", "sub/Dockerfile"], &archive);
    let script = "ls -A /piped; cat /piped/yes";
    assert_eq!(
        builder.bolt(&["run", "x:1", "/bin/sh", "-c", script]),
        "yes\npiped"
    );
    pipe(&[], b"FROM demo\nRUN echo alone > /alone\n");
    assert_eq!(
        builder.bolt(&["run", "x:1", "/bin/cat", "/alone"]),
        "alone\n"
    );

    // An address for the context, with the Dockerfile from here.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/c.tar", listener.local_addr().unwrap());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).unwrap();
            let length = archive.len();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&archive).unwrap();
        }
    });
    let more = format!("--build-context=more={address}");
    let args = ["build", "--progress=plain", "-t", "x:1", &more, &address];
    let dockerfile = "FROM demo\nCOPY yes /one\nCOPY --from=more /yes /two\n";
    for local in [false, true] {
        let mut args = args.to_vec();
        args.extend(if local {
            ["-f", "-"]
        } else {
            ["-f", "sub/Dockerfile"]
        });
        let piped = std::process::Stdio::piped;
        let mut command = docker_command(server, &args).unwrap();
        command.env("DOCKER_BUILDKIT", "1").stdin(piped());
        let mut child = command.stderr(piped()).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(dockerfile.as_bytes()).unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        let script = if local {
            "cat /one /two"
        } else {
            "cat /piped/yes"
        };
        let expected = if local { "pipedpiped" } else { "piped" };
        let seen = builder.bolt(&["run", "x:1", "/bin/sh", "-c", script]);
        assert_eq!(seen, expected);
    }
    // Buildx looks for a policy in the context first. The build uses that same
    // copy, so each of the two builds has asked once for each context.
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 4);

    // A directory of a tag in a Git repository.
    let served = project.with_file_name("served");
    let repository = served.join("r.git");
    fs::create_dir_all(repository.join("app")).unwrap();
    let git = |args: &[&str]| {
        let done = Command::new("git")
            .current_dir(&repository)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .status()
            .unwrap();
        assert!(done.success());
    };
    git(&["init", "-q", "-b", "main"]);
    let text = "FROM demo\nCOPY file /cloned\n";
    fs::write(repository.join("app/Dockerfile"), text).unwrap();
    fs::write(repository.join("app/file"), "tagged").unwrap();
    fs::write(repository.join(".git/git-daemon-export-ok"), "").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["tag", "v1"]);
    fs::write(repository.join("app/file"), "later").unwrap();
    git(&["commit", "-q", "-a", "-m", "two"]);
    // Ask the system for a free port. The server cannot do that itself.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let mut daemon = Command::new("git")
        .arg("daemon")
        .arg(format!("--base-path={}", served.display()))
        .args(["--listen=127.0.0.1", "--reuseaddr"])
        .arg(format!("--port={port}"))
        .process_group(0)
        .spawn()
        .unwrap();
    let ready = (0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    let address = format!("git://127.0.0.1:{port}/r.git#v1:app");
    let args = ["build", "--progress=plain", "-t", "x:1", &address];
    let mut command = docker_command(server, &args).unwrap();
    let output = command.env("DOCKER_BUILDKIT", "1").output().unwrap();
    // SAFETY: the server's own process group, which is not reaped yet.
    unsafe { libc::kill(-(daemon.id() as i32), libc::SIGTERM) };
    daemon.wait().unwrap();
    assert!(ready);
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    let seen = builder.bolt(&["run", "x:1", "/bin/cat", "/cloned"]);
    assert_eq!(seen, "tagged");

    // The same over SSH, where the client lends its agent without being asked.
    let ssh = ssh::Ssh::start(server.base.join("ssh"));
    let address = format!("{}{}", ssh.address, repository.display());
    let args = ["build", "--progress=plain", "-t", "x:1"];
    let mut command = docker_command(server, &args).unwrap();
    let output = command
        .env("DOCKER_BUILDKIT", "1")
        .env("SSH_AUTH_SOCK", &ssh.agent)
        .arg(format!("{address}#v1:app"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    write(
        "Dockerfile",
        &format!("FROM demo\nADD {address}#v1:app /added/\n"),
    );
    let key = format!("default={}", ssh.agent.display());
    let (worked, text) = build(&["--ssh", &key]);
    assert!(worked, "{text}");
    let seen = builder.bolt(&["run", "x:1", "/bin/cat", "/added/file"]);
    assert_eq!(seen, "tagged");

    // Bolt cannot check sources, so it must not build as if it had.
    write("Dockerfile", "FROM demo\n");
    write(
        "Dockerfile.rego",
        "package docker\ndecision := {\"allow\": true}\n",
    );
    let (done, text) = build(&[]);
    assert!(!done && text.contains("source policies"), "{text}");
    fs::remove_file(project.join("Dockerfile.rego")).unwrap();

    write("Dockerfile", "FROM demo\nRUN echo before; exit 3\n");
    let (worked, text) = build(&[]);
    assert!(
        !worked && text.contains("before") && text.contains("exit code 3"),
        "{text}"
    );
    let place = server.base.join("refused");
    let refused = format!("type=local,dest={},platform-split=false", place.display());
    let (worked, text) = build(&["--output", &refused]);
    assert!(!worked && text.contains("does not support"), "{text}");

    // Files for the client instead of an image.
    write(
        "Dockerfile",
        "FROM demo AS make\nCOPY large.bin /out/sub/\n\
         RUN cd /out; echo hi > run; chmod 4751 run; ln run twice; ln -s run sub/link; : > empty\n\
         FROM scratch\nCOPY --from=make /out /\n",
    );
    write("large.bin", &large);
    let out = server.base.join("out");
    let place = out.to_str().unwrap();
    // The second one replaces the files of the first.
    for _ in 0..2 {
        let (worked, text) = build(&["-o", place]);
        assert!(worked, "{text}");
    }
    let meta = |name: &str| fs::symlink_metadata(out.join(name)).unwrap();
    assert_eq!(fs::read(out.join("run")).unwrap(), b"hi\n");
    // Docker's client writes the content after the mode, which clears the
    // setuid bit. With Docker's own builder it is lost as well.
    assert_eq!(meta("run").mode() & 0o777, 0o751);
    assert_eq!(meta("run").ino(), meta("twice").ino());
    assert_eq!(meta("empty").len(), 0);
    assert!(fs::read(out.join("sub/large.bin")).unwrap() == large.as_bytes());
    let link = fs::read_link(out.join("sub/link")).unwrap();
    assert_eq!(link, Path::new("run"));
    let archive = server.base.join("out.tar");
    let (worked, text) = build(&["-o", &format!("type=tar,dest={}", archive.display())]);
    assert!(worked, "{text}");
    let mut names: Vec<_> = tar::Archive::new(fs::File::open(&archive).unwrap())
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            if name == "run" {
                assert_eq!(entry.header().mode().unwrap() & 0o7777, 0o4751);
            }
            name
        })
        .collect();
    names.sort();
    let expected = ["empty", "run", "sub/", "sub/large.bin", "sub/link", "twice"];
    assert_eq!(names, expected);
    assert_eq!(builder.contexts(), 0);
}
