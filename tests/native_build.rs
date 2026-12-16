//! Build real Dockerfiles with Bolt's own engine and look at the result from
//! inside a container. Set BOLT_TEST_ROOTFS to an Alpine root filesystem and
//! BOLT_TEST_USERMAP=1 on a host with subordinate user IDs.
use std::{
    fs::{self, DirBuilder},
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Output},
};

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Option<Self> {
        if std::env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
            eprintln!("skipping, set BOLT_TEST_USERMAP=1 on a host with subordinate IDs");
            return None;
        }
        let root = std::env::temp_dir().join(format!("bolt-native-{name}-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::create_dir(root.join("ctx")).unwrap();
        let project = Self(root);
        let rootfs = std::env::var("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
        ok(project.bolt(&["import", "base", &rootfs]));
        Some(project)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"))
            .args(args);
        command
    }

    fn bolt(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.0.join("ctx").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn build(&self, args: &[&str]) -> Output {
        let mut all = vec!["build", "--builder", "native", "-t", "app"];
        all.extend(args);
        all.push("ctx");
        self.bolt(&all)
    }

    fn sh(&self, script: &str) -> String {
        ok(self.bolt(&["run", "app", "/bin/sh", "-c", script]))
    }

    fn id(&self) -> String {
        let text = ok(self.bolt(&["image", "inspect", "app"]));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["Id"].as_str().unwrap().to_owned()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        // Layers belong to mapped users, so only the mapped root can do this.
        let path = self.0.to_str().unwrap().to_owned();
        let _ = self.bolt(&["unshare", "rm", "-rf", &path]);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn cached(output: &Output) -> usize {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.starts_with("CACHED "))
        .count()
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn stages_files_owners_and_commands_reach_the_image() {
    let Some(p) = Project::new("stages") else {
        return;
    };
    p.write("src/a.txt", "one");
    p.write("src/skip.log", "no");
    p.write(".dockerignore", "**/*.log\n");
    fs::set_permissions(p.0.join("ctx/src/a.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    symlink("a.txt", p.0.join("ctx/src/link")).unwrap();
    p.write(
        "Dockerfile",
        "ARG BASE=base\nFROM $BASE AS tools\nWORKDIR /out\nCOPY src ./\n\
         RUN cat a.txt > made && chown 7:8 made && rm /etc/motd\n\
         FROM base AS unused\nRUN false\n\
         FROM $BASE\nENV MODE=prod\nCOPY --from=tools /out /app\n\
         COPY --chown=1234:99 --chmod=600 src/a.txt /app/owned\n\
         USER 1234\nWORKDIR /work\nRUN id -u > mine && test ! -e /dev/nothing\n\
         CMD [\"/bin/sh\",\"-c\",\"echo $MODE $(cat mine)\"]\n",
    );
    ok(p.build(&[]));
    assert_eq!(ok(p.bolt(&["run", "app"])), "prod 1234\n");
    assert_eq!(
        p.sh("cd /app; stat -c '%n %a %u:%g' *; readlink link; stat -c '%u %a' /work"),
        "a.txt 640 0:0\nlink 777 0:0\nmade 644 7:8\nowned 600 1234:99\na.txt\n1234 755\n"
    );
    // Deletions in one stage never reach another one.
    assert_eq!(p.sh("test -e /etc/motd && echo kept"), "kept\n");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn only_changed_steps_run_again() {
    let Some(p) = Project::new("cache") else {
        return;
    };
    p.write("one", "1");
    p.write("two", "2");
    p.write(
        "Dockerfile",
        "FROM base\nARG V=x\nCOPY one /\nRUN cat /one > /r1; rm -rf /media; echo $V > /v\n\
         COPY two /\nRUN cat /two > /r2\n",
    );
    assert_eq!(cached(&p.build(&[])), 0);
    let first = p.id();
    let again = p.build(&[]);
    assert_eq!(cached(&again), 4, "{again:?}");
    assert_eq!(p.id(), first);
    p.write("two", "3");
    assert_eq!(cached(&p.build(&[])), 2);
    assert_eq!(p.sh("cat /r1 /r2 /v; ls -d /media || true"), "13x\n");
    // The old content is still in the cache, and gives the old image.
    p.write("two", "2");
    assert_eq!(cached(&p.build(&[])), 4);
    assert_eq!(p.id(), first);
    assert_eq!(cached(&p.build(&["--build-arg", "V=y"])), 1);
    assert_eq!(p.sh("cat /v"), "y\n");
    assert_eq!(cached(&p.build(&["--no-cache"])), 0);
    // Removing images must keep the layers of the cache.
    let steps = fs::read_dir(p.0.join("store").join("build/steps")).unwrap();
    for step in steps {
        let record = fs::read_to_string(step.unwrap().path()).unwrap();
        let layer = record.lines().next().unwrap();
        let pin = p.0.join("store").join(format!("pins/build-{layer}"));
        assert_eq!(fs::read_to_string(pin).unwrap(), format!("{layer}\n"));
    }
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn independent_stages_run_together() {
    let Some(p) = Project::new("parallel") else {
        return;
    };
    let stage = "FROM base\nRUN cat /proc/uptime > /t; sleep 1; cat /proc/uptime >> /t\n";
    p.write(
        "Dockerfile",
        &format!(
            "{}{}FROM base\nCOPY --from=a /t /a\nCOPY --from=b /t /b\n",
            stage.replace("base", "base AS a"),
            stage.replace("base", "base AS b"),
        ),
    );
    ok(p.build(&[]));
    let times = p.sh("cut -d' ' -f1 /a /b");
    let times: Vec<f64> = times.lines().map(|line| line.parse().unwrap()).collect();
    assert!(times[0] < times[3] && times[2] < times[1], "{times:?}");
    p.write(
        "Dockerfile",
        "FROM base AS a\nRUN sleep 30\nFROM base AS b\nRUN exit 4\n\
         FROM base\nCOPY --from=a / /a\nCOPY --from=b / /b\n",
    );
    let start = std::time::Instant::now();
    let output = p.build(&[]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("exit code 4"));
    assert!(start.elapsed().as_secs() < 15);
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn a_failed_build_keeps_the_old_image_and_leaves_no_snapshot() {
    let Some(p) = Project::new("failure") else {
        return;
    };
    p.write("Dockerfile", "FROM base\nRUN echo good > /state\n");
    ok(p.build(&[]));
    let first = p.id();
    for (text, expected) in [
        ("FROM base\nRUN echo bad > /state; exit 3\n", "exit code 3"),
        ("FROM base\nCOPY missing /\n", "not found"),
        ("FROM base\nCOPY --from=base /nothing /\n", "not found"),
        ("FROM base\nUSER nobody-here\nRUN true\n", "nobody-here"),
    ] {
        p.write("Dockerfile", text);
        let output = p.build(&[]);
        let message = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(125), "{message}");
        assert!(message.contains(expected), "{message}");
        assert_eq!(p.id(), first);
    }
    let left = fs::read_dir(p.0.join("store/snapshots")).unwrap().count();
    assert_eq!(left, 0);
    assert_eq!(p.sh("cat /state"), "good\n");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn commands_cannot_reach_the_host() {
    let Some(p) = Project::new("isolation") else {
        return;
    };
    let secret = p.0.join("secret");
    fs::write(&secret, "host").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    p.write(
        "Dockerfile",
        &format!(
            "FROM base\nRUN test ! -e {0} && ! cat /proc/1/root{0} 2>/dev/null && \
             ! nc -w 1 127.0.0.1 {port} </dev/null && ! mount -t tmpfs none /mnt 2>/dev/null\n",
            secret.display()
        ),
    );
    ok(p.build(&[]));
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn mounts_reach_one_step_and_leave_nothing_behind() {
    let Some(p) = Project::new("mounts") else {
        return;
    };
    p.write("src/a", "context");
    p.write("src/hidden", "no");
    p.write("src/bin/tool", "tool");
    p.write(".dockerignore", "src/hidden\nDockerfile\n");
    p.write(
        "Dockerfile",
        "FROM base AS tools\nRUN mkdir /out && echo made > /out/file\n\
         FROM base\n\
         RUN --mount=type=bind,source=src,target=/deep/er/in --mount=from=tools,source=/out,target=/t \\\n\
           --mount=type=bind,source=src/a,target=/one \\\n\
           cat /deep/er/in/a /t/file /one > /seen; ls /deep/er/in >> /seen; \\\n\
           ! touch /deep/er/in/new 2>/dev/null && ! touch /t/new 2>/dev/null\n\
         RUN --mount=target=/ctx,rw --mount=from=tools,target=/all,rw \\\n\
           --mount=source=src/bin,target=/bin2,rw \\\n\
           echo y > /bin2/tool && touch /bin2/y && echo changed > /ctx/src/a && echo x > /ctx/x && rm /all/out/file && cat /ctx/src/a >> /seen\n\
         RUN --mount=type=tmpfs,target=/media,size=1m echo x > /media/x; df /media | grep -c tmpfs >> /seen; true\n\
         RUN --network=none ! wget -T 2 -q http://1.1.1.1 2>/dev/null\n\
         RUN <<EOF\n#!/bin/cat\nscript\nEOF\n",
    );
    ok(p.build(&[]));
    assert_eq!(
        p.sh("cat /seen"),
        "contextmade\ncontexta\nbin\nchanged\n1\n"
    );
    assert_eq!(
        p.sh("ls -d /deep /t /one /ctx /all /media/x 2>/dev/null || echo gone"),
        "gone\n"
    );
    assert_eq!(
        fs::read_to_string(p.0.join("ctx/src/a")).unwrap(),
        "context"
    );
    assert!(!p.0.join("ctx/x").exists() && !p.0.join("ctx/src/bin/y").exists());
    let first = p.id();
    assert_eq!(cached(&p.build(&[])), 6);
    assert_eq!(p.id(), first);
    // The same output of another stage command still counts as unchanged.
    let text = fs::read_to_string(p.0.join("ctx/Dockerfile")).unwrap();
    p.write("Dockerfile", &text.replace("mkdir /out &&", "mkdir /out;"));
    p.write("src/hidden", "changed, but excluded");
    let output = p.build(&[]);
    assert_eq!(cached(&output), 5, "{output:?}");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn cache_mounts_stay_between_builds() {
    let Some(p) = Project::new("caches") else {
        return;
    };
    let write = |round: &str| {
        p.write(
            "Dockerfile",
            &format!(
                "FROM base AS seed\nRUN mkdir /s && echo seed > /s/f\nFROM base\nWORKDIR /w\nARG R={round}\n\
                 RUN --mount=type=cache,target=c echo $R >> c/log; cat c/log > /log\n\
                 RUN --mount=type=cache,target=/o,uid=7,gid=8,mode=0750 stat -c '%u %g %a' /o >> /log\n\
                 RUN --mount=type=cache,target=/f,from=seed,source=/s cat /f/f >> /log; echo $R > /f/f\n\
                 RUN --mount=type=cache,target=/a,id=l,sharing=locked --mount=type=cache,target=/b,id=l,sharing=locked \\\n\
                   echo $R > /a/x && cat /b/x >> /log\n"
            ),
        );
    };
    write("1");
    ok(p.build(&[]));
    assert_eq!(p.sh("cat /log"), "1\n7 8 750\nseed\n1\n");
    write("2");
    ok(p.build(&["--no-cache"]));
    // The seed ran again and is another layer, so its cache starts again too.
    // Docker does the same.
    assert_eq!(p.sh("cat /log"), "1\n2\n7 8 750\nseed\n2\n");
    assert_eq!(p.sh("ls /w /o /f /a /b 2>/dev/null | wc -l"), "1\n");
    // Two stages of one build wait for each other.
    let stage = "RUN --mount=type=cache,target=/l,sharing=locked \
                 test ! -e /l/busy && touch /l/busy && sleep 1 && rm /l/busy && touch /ok\n";
    p.write(
        "Dockerfile",
        &format!(
            "FROM base AS a\n{stage}FROM base AS b\n{stage}FROM base\nCOPY --from=a /ok /a\nCOPY --from=b /ok /b\n"
        ),
    );
    ok(p.build(&[]));
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn secrets_and_agents_are_lent_to_one_step() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
    };
    let Some(p) = Project::new("secrets") else {
        return;
    };
    let value = "correct-horse-battery";
    fs::write(p.0.join("token"), value).unwrap();
    p.write(
        "Dockerfile",
        "FROM base\n\
         RUN --mount=type=secret,id=token,required --mount=type=secret,id=env,env=TOKEN \\\n\
           wc -c < /run/secrets/token > /size; echo ${#TOKEN} >> /size; stat -c '%u %a' /run/secrets/token >> /size\n\
         RUN --mount=type=secret,id=token,target=/k,uid=5,mode=0440 stat -c '%u %a' /k >> /size\n\
         RUN --mount=type=secret,id=absent test ! -e /run/secrets/absent\n\
         RUN test ! -e /run/secrets && test -z \"$TOKEN\"\n",
    );
    let options = [
        "--secret",
        "id=token,src=token",
        "--secret",
        "id=env,env=SECRET_VALUE",
    ];
    let build = |extra: &[&str]| {
        let mut args = vec!["build", "--builder", "native", "-t", "app"];
        args.extend(options);
        args.extend(extra);
        args.push("ctx");
        p.command(&args)
            .env("SECRET_VALUE", format!("{value}!"))
            .output()
            .unwrap()
    };
    let output = build(&[]);
    assert!(!String::from_utf8_lossy(&output.stderr).contains(value));
    ok(output);
    assert_eq!(p.sh("cat /size"), "21\n22\n0 400\n5 440\n");
    // A new value is not a reason to run the step again, as in Docker.
    fs::write(p.0.join("token"), "other").unwrap();
    assert_eq!(cached(&build(&[])), 4);
    let store = p.0.join("store").to_str().unwrap().to_owned();
    let found = p.bolt(&["unshare", "grep", "-rlF", value, &store]);
    assert_eq!(String::from_utf8_lossy(&found.stdout), "");
    // The store makes flat trees of images in the background, and grep
    // reports a temporary directory that vanished while it searched.
    let vanished = String::from_utf8_lossy(&found.stderr)
        .lines()
        .all(|line| line.ends_with("No such file or directory"));
    let code = found.status.code();
    assert!(
        code == Some(1) || (code == Some(2) && vanished),
        "{found:?}"
    );
    // Only a step that really runs needs its secret.
    let missing = p.build(&["--no-cache"]);
    assert!(String::from_utf8_lossy(&missing.stderr).contains("secret token is required"));

    let socket = p.0.join("agent");
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 5];
            while stream.read_exact(&mut request).is_ok() {
                stream.write_all(b"\0\0\0\x03key").unwrap();
            }
        }
    });
    p.write(
        "Dockerfile",
        "FROM base\nRUN --mount=type=ssh,uid=9 stat -c '%F %u %a' $SSH_AUTH_SOCK > /agent; \\\n\
         printf '\\0\\0\\0\\1\\13' | nc local:$SSH_AUTH_SOCK >> /agent; \\\n\
         printf '\\0\\0\\0\\1\\23' | nc local:$SSH_AUTH_SOCK | od -An -tu1 >> /agent; true\n",
    );
    let agent = format!("default={}", socket.display());
    ok(p.build(&["--ssh", &agent]));
    let seen = p.sh("head -1 /agent");
    assert_eq!(seen, "socket 9 600\n");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn commands_cannot_redirect_the_cleanup_of_mount_points() {
    let Some(p) = Project::new("redirect") else {
        return;
    };
    let victim = p.0.join("victim");
    fs::create_dir_all(victim.join("q/r")).unwrap();
    p.write(
        "Dockerfile",
        &format!(
            "FROM base\nRUN --mount=type=tmpfs,target=/p/q/r mv /p /moved && ln -s {} /p\n",
            victim.display()
        ),
    );
    ok(p.build(&[]));
    assert!(victim.join("q/r").is_dir());
    assert_eq!(p.sh("test -L /p && ls /moved/q"), "r\n");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn the_command_line_adds_contexts_and_host_names() {
    let Some(p) = Project::new("contexts") else {
        return;
    };
    let docs = p.0.join("docs");
    fs::create_dir_all(docs.join("sub")).unwrap();
    fs::write(docs.join("a"), "one").unwrap();
    fs::write(docs.join("sub/b"), "two").unwrap();
    fs::write(docs.join("skip"), "").unwrap();
    fs::write(docs.join(".dockerignore"), "skip\n").unwrap();
    p.write(
        "Dockerfile",
        "FROM missing:1 AS tools\nRUN false\nFROM base\nCOPY --from=docs . /docs\n\
         RUN --mount=from=docs,source=sub,target=/d cat /d/b /etc/hosts > /seen\n\
         RUN --network=none grep -c lan /etc/hosts >> /seen\nCOPY --from=tools /etc/hosts /h\n",
    );
    let context = format!("--build-context=docs={}", docs.display());
    let options = [
        context.as_str(),
        "--build-context",
        "tools=docker-image://base",
        "--add-host=db.lan:10.1.2.3",
        "--add-host",
        "six.lan=[::5]",
    ];
    ok(p.build(&options));
    assert_eq!(
        p.sh("cat /seen; ls -A /docs; grep -c lan /etc/hosts || true"),
        "two127.0.0.1\tlocalhost buildkitsandbox\n::1\tlocalhost ip6-localhost ip6-loopback\n\
         10.1.2.3\tdb.lan\n::5\tsix.lan\n2\n.dockerignore\na\nsub\n0\n"
    );
    // The context itself is one more cached step.
    assert_eq!(cached(&p.build(&options)), 5);
    fs::write(docs.join("skip"), "changed, but excluded").unwrap();
    assert_eq!(cached(&p.build(&options)), 5);
    let others = [&options[..4], &["--add-host", "six.lan=::6"]].concat();
    // Only what comes before the first command: the context and its copy.
    assert_eq!(cached(&p.build(&others)), 2);
    fs::write(docs.join("a"), "three").unwrap();
    ok(p.build(&options));
    assert_eq!(p.sh("cat /docs/a"), "three");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn steps_move_to_another_store() {
    let Some(p) = Project::new("transfer") else {
        return;
    };
    p.write("f", "1");
    p.write(
        "Dockerfile",
        "FROM base AS tools\nRUN mkdir /o && echo tool > /o/t && chown 3:4 /o/t\nFROM base\nWORKDIR /w/x\n\
         COPY f .\nRUN rm /etc/motd; ln -s x /l; mkdir -m 0711 /d; dd if=/dev/urandom of=/r bs=1M count=3\n\
         COPY --from=tools /o /o\n",
    );
    let cache = p.0.join("steps").display().to_string();
    let to = format!("--cache-to=type=local,dest={cache}");
    let from = format!("--cache-from=type=local,src={cache}");
    ok(p.build(&[&to]));
    let first = p.id();
    let content =
        "cat /w/x/f /o/t; stat -c '%u %g %a' /o/t /d /w; readlink /l; md5sum /r; ls /etc/motd 2>&1 || true";
    let files = p.sh(content);

    let other = |args: &[&str]| {
        p.command(args)
            .env("BOLT_HOME", p.0.join("other"))
            .output()
            .unwrap()
    };
    let rootfs = std::env::var("BOLT_TEST_ROOTFS").unwrap();
    ok(other(&["import", "base", &rootfs]));
    let build = ["build", "--builder", "native", "-t", "app", &from, "ctx"];
    let output = other(&build);
    // The image does not contain the other stage, so its command runs again.
    // It writes the same files, and then the copy needs no new layer.
    assert_eq!(cached(&output), 4, "{output:?}");
    ok(output);

    ok(p.build(&[&format!("{to},mode=max")]));
    // A build flushes its cache in the background and then leaves a marker.
    let records = p.0.join("other/build");
    let flushed = (0..3000).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::read_dir(&records).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with("synced-")
        })
    });
    assert!(flushed);
    // The flush can still be writing there for a moment.
    for attempt in 0.. {
        match fs::remove_dir_all(&records) {
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 100 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => {
                result.unwrap();
                break;
            }
        }
    }
    let output = other(&build);
    assert_eq!(cached(&output), 5, "{output:?}");
    let shown = ok(other(&["image", "inspect", "app"]));
    let value: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        value["Id"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("sha256:"),
        first.trim_start_matches("sha256:")
    );
    assert_eq!(ok(other(&["run", "app", "/bin/sh", "-c", content])), files);

    // Damage costs time, not correctness.
    for blob in fs::read_dir(p.0.join("steps/blobs/sha256")).unwrap() {
        let path = blob.unwrap().path();
        if fs::metadata(&path).unwrap().len() > 1 << 20 {
            fs::write(path, "broken").unwrap();
        }
    }
    let third = p.0.join("third");
    let third = |args: &[&str]| p.command(args).env("BOLT_HOME", &third).output().unwrap();
    ok(third(&["import", "base", &rootfs]));
    let output = third(&build);
    assert!(cached(&output) < 5, "{output:?}");
    ok(output);
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn command_line_options_reach_the_image() {
    let Some(p) = Project::new("options") else {
        return;
    };
    p.write("f", "1");
    p.write(
        "Dockerfile",
        "FROM base\nARG GIVEN=no\nLABEL a=file b=file\nRUN echo $GIVEN > /given; cat /sys/class/net/*/address | wc -l > /net\n",
    );
    let output = p
        .command(&[
            "build",
            "--builder=native",
            "-q",
            "-t",
            "app",
            "-t",
            "reg.example/team/app:2",
            "--iidfile",
            "id",
            "--label",
            "b=line",
            "--label",
            "c=$x 'y'",
            "--build-arg",
            "GIVEN",
            "--network",
            "none",
            "ctx",
        ])
        .env("GIVEN", "yes")
        .output()
        .unwrap();
    assert!(output.stderr.is_empty(), "{output:?}");
    let id = ok(output);
    assert_eq!(id.trim(), fs::read_to_string(p.0.join("id")).unwrap());
    assert_eq!(p.sh("cat /given /net"), "yes\n1\n");
    let shown = ok(p.bolt(&["image", "inspect", "reg.example/team/app:2"]));
    let value: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert!(value["Id"]
        .as_str()
        .unwrap()
        .contains(id.trim().trim_start_matches("sha256:")));
    assert_eq!(
        value["Config"]["Labels"],
        serde_json::json!({"a": "file", "b": "line", "c": "$x 'y'"})
    );

    // A quiet build that fails still says why.
    p.write("Dockerfile", "FROM base\nRUN echo details; exit 3\n");
    let output = p.build(&["-q"]);
    assert!(output.stdout.is_empty() && !output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("details"));

    // Files alone need no emulator.
    let other = if cfg!(target_arch = "aarch64") {
        "amd64"
    } else {
        "arm64"
    };
    p.write(
        "Dockerfile",
        "FROM scratch\nARG TARGETARCH BUILDARCH\nCOPY f /$TARGETARCH\n",
    );
    ok(p.build(&["--platform", &format!("linux/{other}")]));
    let shown = ok(p.bolt(&["image", "inspect", "app"]));
    let value: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(value["Architecture"], other);

    let mut build = p.command(&["build", "--builder=native", "-t", "app", "-f", "-", "ctx"]);
    let mut child = build
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        b"FROM base\nCOPY f /piped\n",
    )
    .unwrap();
    ok(child.wait_with_output().unwrap());
    assert_eq!(p.sh("cat /piped"), "1");
}
