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
}

#[test]
#[ignore = "needs BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn independent_stages_run_together() {
    let Some(p) = Project::new("parallel") else {
        return;
    };
    // Each stage waits for a connection from the other one.
    p.write(
        "Dockerfile",
        "FROM base AS a\nRUN nc -l -p 5001 </dev/null >/a & \\\n\
         for i in $(seq 50); do nc -w 1 127.0.0.1 5002 </dev/null && break; sleep 0.1; done; wait; test $i != 50\n\
         FROM base AS b\nRUN nc -l -p 5002 </dev/null >/b & \\\n\
         for i in $(seq 50); do nc -w 1 127.0.0.1 5001 </dev/null && break; sleep 0.1; done; wait; test $i != 50\n\
         FROM base\nCOPY --from=a /a /x\nCOPY --from=b /b /y\n",
    );
    ok(p.build(&[]));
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
