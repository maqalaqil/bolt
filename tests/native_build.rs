//! Build real Dockerfiles with Bolt's own engine and look at the result from
//! inside a container. Set BOLT_TEST_ROOTFS to an Alpine root filesystem and
//! BOLT_TEST_USERMAP=1 on a host with subordinate user IDs.
use std::{
    fs::{self, DirBuilder},
    os::unix::{
        fs::{symlink, DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Output},
};

#[path = "common/ssh.rs"]
mod ssh;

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
    // It writes the marker as synced-KEY.PID first and renames it when the
    // flush is complete, so only the final name means that it is done.
    let records = p.0.join("other/build");
    let flushed = (0..3000).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::read_dir(&records).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with("synced-") && !name.contains('.')
        })
    });
    assert!(flushed);
    // The flush process may not have exited yet.
    for attempt in 0.. {
        match fs::remove_dir_all(&records) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !records.exists() => break,
            // A file it renames can also vanish during the walk.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::NotFound
                ) && attempt < 1500 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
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

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn files_leave_the_store_instead_of_an_image() {
    use std::os::unix::fs::MetadataExt;
    let Some(p) = Project::new("output") else {
        return;
    };
    p.write(
        "Dockerfile",
        "FROM base AS make\nRUN mkdir -p /out/sub; cd /out; echo old > sub/gone; echo hi > run; \\\n\
         chmod 751 run; ln run twice; ln -s run sub/link; chown 7:8 sub\n\
         RUN rm /out/sub/gone\nFROM scratch AS files\nCOPY --from=make /out /\nFROM scratch AS none\n",
    );
    let build = |args: &[&str]| {
        let mut all = vec!["build", "--builder=native"];
        all.extend(args);
        all.push("ctx");
        p.bolt(&all)
    };
    for _ in 0..2 {
        let output = build(&["--target=files", "-o", "out/dir"]);
        assert!(output.status.success() && output.stdout.is_empty());
    }
    let out = p.0.join("out/dir");
    let meta = |name: &str| fs::symlink_metadata(out.join(name)).unwrap();
    assert_eq!(fs::read(out.join("run")).unwrap(), b"hi\n");
    assert_eq!(meta("run").mode() & 0o7777, 0o751);
    assert_eq!(meta("run").ino(), meta("twice").ino());
    // The files belong to whoever runs the build.
    assert_eq!(meta("sub").uid(), fs::metadata(&p.0).unwrap().uid());
    let names = |bytes: &[u8]| -> Vec<(String, u64)> {
        tar::Archive::new(bytes)
            .entries()
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.path().unwrap().display().to_string();
                (name, entry.header().uid().unwrap())
            })
            .collect()
    };
    let expected = [("run", 0), ("sub/", 7), ("sub/link", 0), ("twice", 0)]
        .map(|(name, user)| (name.to_owned(), user));
    let output = build(&["--target=files", "-o", "-"]);
    assert!(output.status.success());
    assert_eq!(names(&output.stdout), expected);
    ok(build(&[
        "--target=files",
        "--output",
        "type=tar,dest=out/a.tar",
    ]));
    assert_eq!(names(&fs::read(p.0.join("out/a.tar")).unwrap()), expected);

    ok(build(&["--target=none", "-o", "nothing"]));
    assert_eq!(fs::read_dir(p.0.join("nothing")).unwrap().count(), 0);
    // A whole system has files that the caller could not read in the store.
    ok(build(&["--target=make", "-o", "all"]));
    assert!(p.0.join("all/bin/sh").symlink_metadata().is_ok());
    p.write("Dockerfile", "FROM base AS files\nRUN exit 3\n");
    assert!(!build(&["-o", "type=tar,dest=out/a.tar"]).status.success());
    assert_eq!(names(&fs::read(p.0.join("out/a.tar")).unwrap()), expected);
    let listed = ok(p.bolt(&["images"]));
    assert!(!listed.contains("app"), "{listed}");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn sources_come_from_addresses_and_keep_their_parents() {
    use std::{
        io::{BufRead, BufReader, Write},
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };
    let Some(p) = Project::new("sources") else {
        return;
    };
    p.write("src/a/one.txt", "1");
    p.write("src/a/one.md", "1");
    p.write("src/two.txt", "2");
    for (path, mode) in [
        ("src", 0o755),
        ("src/a", 0o700),
        ("src/a/one.txt", 0o600),
        ("src/two.txt", 0o644),
    ] {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(p.0.join("ctx").join(path), mode).unwrap();
    }
    let archive = {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o640);
        header.set_uid(7);
        header.set_gid(8);
        tar.append_data(&mut header, "in/side", &b"in"[..]).unwrap();
        tar.into_inner().unwrap()
    };
    for (program, name) in [("xz", "a.xz"), ("bzip2", "a.bz2"), ("zstd", "a.zst")] {
        let mut child = Command::new(program)
            .arg("-c")
            .stdin(std::process::Stdio::piped())
            .stdout(fs::File::create(p.0.join("ctx").join(name)).unwrap())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&archive).unwrap();
        assert!(child.wait().unwrap().success());
        let mode = fs::Permissions::from_mode(0o644);
        fs::set_permissions(p.0.join("ctx").join(name), mode).unwrap();
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            count.fetch_add(1, Ordering::SeqCst);
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().unwrap().unwrap();
            lines
                .take_while(|line| !line.as_ref().unwrap().is_empty())
                .count();
            let body: &[u8] = if first.contains(".tar") {
                &archive
            } else {
                b"body"
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nLast-Modified: Mon, 01 Jan 2001 00:00:00 GMT\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    });
    let digest = "230d8358dc8e8890b4c58deeb62912ee2f20357ae92a5cc861b98e68fe31acb5";
    p.write(
        "Dockerfile",
        &format!(
            "FROM base\n\
             COPY --parents --exclude=**/*.md src/a src/./*.txt /p/\n\
             ADD {address}/d/f.bin?x=1 {address}/i.tar src/two.txt /r/\n\
             ADD --checksum=sha256:{digest} --chmod=755 {address}/d/f.bin?x=1 /single\n\
             ADD --unpack {address}/i.tar /u/\n\
             ADD a.xz a.bz2 /x/\nADD a.zst /z/\nADD --unpack=false a.xz /kept/\n"
        ),
    );
    ok(p.build(&[]));
    // Three steps and the two stages of looking at the cache need each
    // address, but the server sees only one request for it.
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    let script = "cd /; find p r single u x z kept -exec stat -c '%n %a %u:%g' {} + | sort; \
                  stat -c %Y /r/f.bin; cat /single";
    assert_eq!(
        p.sh(script),
        "kept 755 0:0\nkept/a.xz 644 0:0\n\
         p 755 0:0\np/src 755 0:0\np/src/a 700 0:0\np/src/a/one.txt 600 0:0\np/two.txt 644 0:0\n\
         r 755 0:0\nr/f.bin 600 0:0\nr/i.tar 600 0:0\nr/two.txt 644 0:0\nsingle 755 0:0\n\
         u 755 0:0\nu/in 755 0:0\nu/in/side 640 7:8\n\
         x 755 0:0\nx/in 755 0:0\nx/in/side 640 7:8\n\
         z 755 0:0\nz/in 755 0:0\nz/in/side 640 7:8\n\
         978307200\nbody"
    );
    assert_eq!(cached(&p.build(&[])), 7);
    p.write(
        "Dockerfile",
        &format!(
            "FROM base\nADD --checksum=sha256:{} {address}/d/other /x\n",
            "0".repeat(64)
        ),
    );
    let output = p.build(&[]);
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("digest mismatch"), "{text}");
}

#[test]
#[ignore = "needs xz, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn contexts_arrive_on_standard_input_and_from_addresses() {
    use std::io::{BufRead, BufReader, Write};
    let Some(p) = Project::new("arrive") else {
        return;
    };
    let archive = {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, text) in [
            ("Dockerfile", "FROM base\nCOPY . /c/\n"),
            ("sub/Other", "FROM base\nCOPY sub /s/\n"),
            ("sub/f", "text"),
            ("skip", ""),
            (".dockerignore", "skip\nDockerfile\n"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o640);
            header.set_uid(7);
            tar.append_data(&mut header, name, text.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap()
    };
    let pipe = |mut command: Command, input: &[u8]| {
        let piped = std::process::Stdio::piped;
        let mut child = command
            .stdin(piped())
            .stdout(piped())
            .stderr(piped())
            .spawn()
            .unwrap();
        // A refused context is not read to its end.
        let _ = child.stdin.take().unwrap().write_all(input);
        child.wait_with_output().unwrap()
    };
    let build = |extra: &[&str], input: &[u8]| {
        let args = [&["build", "--builder=native", "-t", "app"], extra].concat();
        pipe(p.command(&args), input)
    };
    let mut xz = Command::new("xz");
    xz.arg("-c");
    let xz = pipe(xz, &archive).stdout;
    let mut gzip = Command::new("gzip");
    gzip.arg("-c");
    let gzip = pipe(gzip, &archive).stdout;
    let script = "find /c -exec stat -c '%n %a %u' {} + | sort";
    let expected = "/c 755 0\n/c/.dockerignore 640 0\n/c/sub 755 0\n\
                    /c/sub/Other 640 0\n/c/sub/f 640 0\n";
    for input in [&archive, &gzip, &xz] {
        ok(build(&["-"], input));
        assert_eq!(p.sh(script), expected);
    }
    ok(build(&["-f", "sub/Other", "-"], &archive));
    assert_eq!(p.sh("cat /s/f"), "text");
    ok(build(&["-"], b"FROM base\nRUN echo alone > /alone\n"));
    assert_eq!(p.sh("cat /alone"), "alone\n");
    for (extra, input, expected) in [
        (&["-f", "x", "-"][..], &archive[..], "cannot locate"),
        (
            &["-f", "x", "-"][..],
            &b"FROM base\n"[..],
            "expected a tar archive",
        ),
        (&["-f", "-", "-"][..], &b""[..], "cannot be both"),
        (&["-"][..], &b""[..], "is empty"),
        (&["-"][..], &b"FROM base\nCOPY f /\n"[..], "not found"),
    ] {
        let output = build(extra, input);
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && text.contains(expected),
            "{text}"
        );
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().unwrap().unwrap();
            lines
                .take_while(|line| !line.as_ref().unwrap().is_empty())
                .count();
            let body: &[u8] = if first.contains(".tar") {
                &archive
            } else {
                b"FROM base\nCOPY --from=more sub/f /more\n"
            };
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    });
    let tar = format!("{address}/c.tar");
    ok(build(&[&tar], b""));
    assert_eq!(p.sh(script), expected);
    let more = format!("--build-context=more={tar}");
    ok(build(&[&more, &format!("{address}/Dockerfile")], b""));
    assert_eq!(p.sh("cat /more"), "text");
    // Nothing of them is kept.
    let left = fs::read_dir(p.0.join("store/build/contexts")).unwrap();
    assert_eq!(left.count(), 0);
}

#[test]
#[ignore = "needs git, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn sources_come_from_git_repositories() {
    let Some(p) = Project::new("git") else {
        return;
    };
    let work = p.0.join("work");
    fs::create_dir_all(work.join("docs")).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        ok(output).trim().to_owned()
    };
    let write = |name: &str, text: &str| fs::write(work.join(name), text).unwrap();
    git(&["init", "-q", "-b", "main"]);
    write("docs/a", "first");
    write("tool", "tool");
    fs::set_permissions(work.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["tag", "-a", "v1", "-m", "v1"]);
    let first = git(&["rev-parse", "HEAD"]);
    write("docs/a", "second");
    git(&["commit", "-q", "-a", "-m", "two"]);
    fs::create_dir(p.0.join("served")).unwrap();
    let bare = p.0.join("served/r.git");
    let publish = || {
        let _ = fs::remove_dir_all(&bare);
        git(&["clone", "-q", "--bare", ".", bare.to_str().unwrap()]);
        fs::write(bare.join("git-daemon-export-ok"), "").unwrap();
    };
    publish();
    // Ask the system for a free port. The server cannot do that itself.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut server = Command::new("git")
        .arg("daemon")
        .arg(format!("--base-path={}", p.0.join("served").display()))
        .args([
            "--listen=127.0.0.1",
            &format!("--port={port}"),
            "--reuseaddr",
        ])
        .process_group(0)
        .spawn()
        .unwrap();
    let ready = (0..500).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    assert!(ready);
    let address = format!("git://127.0.0.1:{port}/r.git");
    p.write(
        "Dockerfile",
        &format!(
            "FROM base\nADD {address} /new/\nADD {address}#v1:docs /old\n\
             ADD --checksum={first} {address}#{first} /pinned/\n\
             ADD --keep-git-dir {address}#v1 /kept/\n"
        ),
    );
    ok(p.build(&[]));
    let script = "cat /new/docs/a /old/a /pinned/docs/a; echo; cat /kept/.git/HEAD; \
                  find /new -exec stat -c '%n %a %u' {} + | sort";
    assert_eq!(
        p.sh(script),
        format!(
            "secondfirstfirst\n{first}\n\
             /new 755 0\n/new/docs 755 0\n/new/docs/a 644 0\n/new/tool 755 0\n"
        )
    );
    assert_eq!(cached(&p.build(&[])), 4);
    write("docs/a", "third");
    git(&["commit", "-q", "-a", "-m", "three"]);
    publish();
    // Only the branch has moved.
    assert_eq!(cached(&p.build(&[])), 0);
    assert_eq!(p.sh("cat /new/docs/a"), "third");
    p.write(
        "Dockerfile",
        &format!("FROM base\nADD --checksum={first} {address} /x/\n"),
    );
    let output = p.build(&[]);
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && text.contains("expected commit"),
        "{text}"
    );
    // A whole build from a directory of the repository.
    write("docs/Other", "FROM base\nCOPY . /ctx/\n");
    write("docs/Other.dockerignore", "Other*\n");
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "four"]);
    publish();
    let build = |address: &str, name: &str| {
        let args = [
            "build",
            "--builder=native",
            "-t",
            "app",
            "-f",
            name,
            address,
        ];
        p.bolt(&args)
    };
    ok(build(&format!("{address}#main:docs"), "Other"));
    assert_eq!(p.sh("cd /ctx; ls -A; cat a"), "a\nthird");
    let output = build(&format!("{address}#v1"), "Other");
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && text.contains("cannot locate the Dockerfile"),
        "{text}"
    );
    // The daemon is a child of `git`, in the same process group.
    let group = format!("-{}", server.id());
    let _ = Command::new("kill").args(["--", &group]).status();
    let _ = server.wait();
}

#[test]
#[ignore = "needs git, sshd, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn private_repositories_open_with_a_lent_agent() {
    let Some(p) = Project::new("git-ssh") else {
        return;
    };
    let mut server = ssh::Ssh::start(p.0.join("ssh"));
    let repository = p.0.join("private");
    fs::create_dir(&repository).unwrap();
    fs::write(repository.join("a"), "private").unwrap();
    fs::write(repository.join("Dockerfile"), "FROM base\nCOPY a /ctx\n").unwrap();
    ssh::commit(&repository);
    let address = format!("{}{}", server.address, repository.display());
    p.write(
        "Dockerfile",
        &format!("FROM base\nADD {address}#main /new/\n"),
    );
    let refused = |output: Output, reason: &str| {
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && text.contains(reason), "{text}");
    };
    refused(p.build(&[]), "--ssh default");
    let agent = format!("default={}", server.agent.display());
    ok(p.build(&["--ssh", &agent]));
    assert_eq!(p.sh("cat /new/a"), "private");
    assert_eq!(cached(&p.build(&["--ssh", &agent])), 1);

    // As the context, with the agent of the environment.
    let build = |agent: &std::path::Path| {
        let args = ["build", "--builder=native", "-t", "app", &address];
        let mut command = p.command(&args);
        command.env("SSH_AUTH_SOCK", agent).output().unwrap()
    };
    ok(build(&server.agent));
    assert_eq!(p.sh("cat /ctx"), "private");
    refused(build(&p.0.join("nothing")), "opening the SSH agent");
    // A known host must keep its key.
    server.change_host_key();
    refused(build(&server.agent), "Host key verification failed");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn stage_cache_filters_rerun_only_requested_stages_from_cli_and_compose() {
    let Some(p) = Project::new("stage-filter") else {
        return;
    };
    // Secret values are outside the cache key. The recorded lengths show
    // exactly which steps executed, independently of the progress display.
    p.write(
        "Dockerfile",
        "FROM base AS deps\n\
         RUN --mount=type=secret,id=key echo $(wc -c < /run/secrets/key) > /first\n\
         FROM deps AS package\n\
         RUN --mount=type=secret,id=key echo $(wc -c < /run/secrets/key) > /second\n",
    );
    p.write(
        "compose.yaml",
        r#"
services:
  app:
    image: app
    build:
      context: .
      no_cache_filter: [package]
      secrets: [key]
secrets:
  key: {file: ./key}
"#,
    );
    p.write(".dockerignore", "key\n");
    let input = "--secret=id=key,src=ctx/key";
    p.write("key", "abc");
    ok(p.build(&[input]));
    assert_eq!(p.sh("cat /first /second"), "3\n3\n");
    p.write("key", "abcd");
    ok(p.build(&[input, "--no-cache-filter=PACKAGE"]));
    assert_eq!(p.sh("cat /first /second"), "3\n4\n");
    p.write("key", "abcde");
    ok(p.bolt(&["compose", "-f", "ctx/compose.yaml", "build", "app"]));
    assert_eq!(p.sh("cat /first /second"), "3\n5\n");
    ok(p.build(&[input, "--no-cache-filter", "deps,package"]));
    assert_eq!(p.sh("cat /first /second"), "5\n5\n");
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn compose_files_use_every_setting_of_the_builder() {
    let Some(p) = Project::new("compose") else {
        return;
    };
    p.write("f", "context");
    p.write("more/g", "more");
    p.write("key", "from a file");
    p.write(".env", "TOKEN=from .env\n");
    // `web` comes first by name, and needs the image of `zero`.
    p.write(
        "compose.yaml",
        r#"
name: shop
services:
  web:
    build:
      context: .
      dockerfile_inline: |
        FROM base
        COPY f /f
        COPY --from=files g /g
        COPY --from=first /made /made
        RUN --mount=type=secret,id=one --mount=type=secret,id=TOKEN --mount=type=secret,id=text \
            cd /run/secrets && for s in one TOKEN text; do cat $$s; echo; done > /secrets
        RUN grep db.lan /etc/hosts | grep -o '^[0-9.]*' > /host; cat /sys/class/net/*/address | wc -l > /net
      additional_contexts: {files: ./more, first: "service:zero"}
      secrets: [{source: key, target: one}, TOKEN, text]
      labels: {team: "a=b"}
      extra_hosts: ["db.lan:10.1.2.3"]
      network: none
      tags: [other:2]
  zero:
    build: {dockerfile_inline: "FROM base\nRUN echo zero > /made"}
secrets:
  key: {file: ./key}
  TOKEN: {environment: TOKEN}
  text: {content: inline}
"#,
    );
    let compose = |args: &[&str]| {
        let mut command = p.command(&["compose"]);
        command.current_dir(p.0.join("ctx")).args(args);
        command.output().unwrap()
    };
    ok(compose(&["build", "web"]));
    let seen = ok(p.bolt(&[
        "run",
        "other:2",
        "/bin/sh",
        "-c",
        "cat /f /g /made /secrets /host /net",
    ]));
    assert_eq!(
        seen,
        "contextmorezero\nfrom a file\nfrom .env\ninline\n10.1.2.3\n1\n"
    );
    let shown = ok(p.bolt(&["image", "inspect", "shop-web"]));
    let value: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(
        value["Config"]["Labels"],
        serde_json::json!({"team": "a=b"})
    );

    // Nothing runs again: one step of `zero`, the copy of `files`, and five of
    // `web`. A missing value stops the build.
    let output = compose(&["build"]);
    assert_eq!(cached(&output), 7, "{output:?}");
    ok(output);
    p.write(".env", "");
    let error = compose(&["build"]);
    assert!(String::from_utf8_lossy(&error.stderr).contains("TOKEN is not set"));
}
