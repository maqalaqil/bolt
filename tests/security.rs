//! The system call filter of running containers, seen from inside.
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-security-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let store = Self(path);
        let rootfs = env::var("BOLT_TEST_ROOTFS").unwrap();
        store.ok(&["import", "demo", &rootfs]);
        store
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let path = self.0.to_str().unwrap().to_owned();
        self.run(&["stop", "-t", "0", "app"]);
        if !self.run(&["unshare", "rm", "-rf", &path]).status.success() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

const PROFILE: &str = r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[
    {"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":28}]}"#;
// Mode 2 is a filter. A second filter would cost every call of the program.
const STATUS: &str = "grep -E '^Seccomp' /proc/self/status";
const NEST: &str = "unshare -U echo nested 2>/dev/null || echo refused";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn every_container_has_one_filter() {
    let store = Store::new("filter");
    fs::write(store.0.join("profile.json"), PROFILE).unwrap();
    for (options, nested) in [
        (&[][..], "refused\n"),
        (&["--read-only"], "refused\n"),
        (&["--cap-drop", "ALL"], "refused\n"),
        (&["--security-opt", "no-new-privileges"], "refused\n"),
        (&["--security-opt", "seccomp=builtin"], "refused\n"),
        (&["--security-opt=seccomp=unconfined"], "nested\n"),
        (&["--security-opt", "seccomp:unconfined"], "nested\n"),
        (&["--security-opt", "seccomp=profile.json"], "nested\n"),
        (&["--privileged"], "nested\n"),
    ] {
        let shell = |script| {
            let args = [&["run"], options, &["demo", "sh", "-c", script]].concat();
            store.ok(&args)
        };
        assert_eq!(
            shell(STATUS),
            "Seccomp:\t2\nSeccomp_filters:\t1\n",
            "{options:?}"
        );
        assert_eq!(shell(NEST), nested, "{options:?}");
    }
    let args = ["run", "--security-opt", "seccomp=profile.json", "demo"];
    let output = store.run(&[&args[..], &["mkdir", "/new"]].concat());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("No space left"), "{output:?}");
    // The prepared program and one that is compiled for the options agree.
    assert_eq!(store.ok(&["snapshot", "demo", "copy", "true"]), "");
    let output = store.run(&["run", "--security-opt", "seccomp=missing", "demo"]);
    assert_eq!(output.status.code(), Some(125), "{output:?}");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn exec_and_compose_keep_the_filter() {
    let store = Store::new("exec");
    fs::write(store.0.join("profile.json"), PROFILE).unwrap();
    for (option, nested) in [("builtin", "refused\n"), ("unconfined", "nested\n")] {
        let option = format!("seccomp={option}");
        let start = ["run", "-d", "--name", "app", "--security-opt", &option];
        store.ok(&[&start[..], &["demo", "sleep", "60"]].concat());
        assert_eq!(
            store.ok(&["exec", "app", "sh", "-c", STATUS]),
            "Seccomp:\t2\nSeccomp_filters:\t1\n"
        );
        assert_eq!(store.ok(&["exec", "app", "sh", "-c", NEST]), nested);
        store.ok(&["stop", "-t", "0", "app"]);
    }
    let project = store.0.join("project");
    fs::create_dir(&project).unwrap();
    fs::rename(store.0.join("profile.json"), project.join("profile.json")).unwrap();
    fs::write(
        project.join("compose.yaml"),
        "services:\n  job:\n    image: demo\n    security_opt: [seccomp:profile.json]\n    \
         command: [sh, -c, 'mkdir /new 2>&1 || true']\n",
    )
    .unwrap();
    let output = store.ok(&["compose", "-f", "project/compose.yaml", "up"]);
    assert!(output.contains("No space left"), "{output}");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS"]
fn no_filter_starts_a_command_before_init() {
    let store = Store::new("init");
    let run = |refused: &str| {
        let profile = PROFILE.replace(r#""mkdir","mkdirat""#, refused);
        fs::write(store.0.join("profile.json"), profile).unwrap();
        let script = "echo started; tr '\\0' ' ' </proc/1/cmdline";
        let args = ["run", "--init", "--security-opt", "seccomp=profile.json"];
        store.run(&[&args[..], &["demo", "sh", "-c", script]].concat())
    };
    // Init needs neither of these to become ready.
    let output = run(r#""kill","rt_sigtimedwait""#);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"started\nbolt-init 2 ", "{output:?}");
    // Without these it cannot hold the command back, or tell it to start.
    for refused in [r#""close""#, r#""read""#, r#""execveat""#] {
        let output = run(refused);
        assert!(!output.status.success(), "{refused}: {output:?}");
        assert!(output.stdout.is_empty(), "{refused}: {output:?}");
    }
}
