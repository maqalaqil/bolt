//! Variables that Bolt keeps for a Compose project.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Project(PathBuf);

impl Project {
    fn new(yaml: &str, dotenv: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("bolt-env-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("compose.yaml"), yaml).unwrap();
        fs::write(dir.join(".env"), dotenv).unwrap();
        Self(dir)
    }

    fn run(&self, variables: &[(&str, &str)], args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env_clear()
            .env("BOLT_HOME", self.0.join("store"))
            .envs(variables.iter().copied())
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .arg("compose")
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(&[], args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str], reason: &str) {
        let out = self.run(&[], args);
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(125), "{args:?}: {error}");
        assert!(error.contains(reason), "expected {reason:?} in {error}");
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const YAML: &str = "
name: shop
services:
  a: {image: 'app:${TAG:-none}', command: ['${FULL:-none}']}
";

#[test]
fn kept_variables_win_over_files_and_lose_to_the_shell() {
    let project = Project::new(YAML, "TAG=file\nFULL=v-${TAG}\n");
    fs::write(project.0.join("other"), "TAG=other\n").unwrap();
    let images = ["config", "--images"];
    assert_eq!(project.ok(&images), "app:file\n");
    assert!(!project.0.join("store/compose-env").exists());
    assert_eq!(project.ok(&["env", "set", "TAG=kept", "B=x=y"]), "");
    assert_eq!(project.ok(&images), "app:kept\n");
    assert_eq!(
        project.ok(&["--env-file", "other", "config", "--images"]),
        "app:kept\n"
    );
    // A file that refers to the variable sees the kept value.
    assert!(project.ok(&["config"]).contains("v-kept"));
    let shell = project.run(&[("TAG", "shell")], &images);
    assert_eq!(shell.stdout, b"app:shell\n");

    assert_eq!(project.ok(&["env"]), "B\nTAG\n");
    let all = project.ok(&["env", "ls", "--json"]);
    assert_eq!(all, "{\"B\":\"x=y\",\"TAG\":\"kept\"}\n");
    project.ok(&["env", "rm", "TAG"]);
    assert_eq!(project.ok(&images), "app:file\n");
    project.ok(&["env", "rm", "--all"]);
    assert_eq!(project.ok(&["env", "ls"]), "");
    project.ok(&["env", "rm", "--all"]);
}

#[test]
fn a_value_can_come_from_the_shell_and_stays_private() {
    let project = Project::new(YAML, "");
    let set = project.run(&[("KEY", "s3cret")], &["env", "set", "KEY"]);
    assert!(set.status.success(), "{set:?}");
    assert!(set.stdout.is_empty() && set.stderr.is_empty(), "{set:?}");
    let dir = project.0.join("store/compose-env");
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir.clone()), 0o700);
    assert_eq!(mode(dir.join("shop")), 0o600);

    fs::write(dir.join("shop"), "s3cret").unwrap();
    let out = project.run(&[], &["config"]);
    assert_eq!(out.status.code(), Some(125));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("is damaged"), "{error}");
    assert!(!error.contains("s3cret"), "{error}");
}

#[test]
fn kept_variables_belong_to_one_project_name() {
    let yaml = "name: ${APP:-shop}\nservices: {a: {image: 'app:${TAG:-none}'}}\n";
    let project = Project::new(yaml, "");
    project.ok(&["env", "set", "APP=other", "TAG=1"]);
    // Otherwise the next command would look under another name.
    assert_eq!(project.ok(&["env"]), "APP\nTAG\n");
    assert!(project.ok(&["config"]).contains("name: shop"));
    assert_eq!(project.ok(&["-p", "two", "env"]), "");
    let two = ["-p", "two", "config", "--images"];
    assert_eq!(project.ok(&two), "app:none\n");
    // With a name, the file may be gone.
    fs::remove_file(project.0.join("compose.yaml")).unwrap();
    assert_eq!(project.ok(&["-p", "shop", "env"]), "APP\nTAG\n");
    project.fails(&["env"], "no Compose file");
    project.fails(&["-p", "../shop", "env"], "invalid project name");
}

#[test]
fn invalid_changes_are_refused() {
    let project = Project::new(YAML, "");
    project.fails(&["env", "set"], "usage:");
    project.fails(&["env", "show"], "usage:");
    project.fails(&["env", "rm", "--every"], "usage:");
    project.fails(&["env", "set", "=x"], "invalid variable name");
    project.fails(&["env", "set", "A B=x"], "invalid variable name");
    project.fails(&["env", "set", "A=1", "NONE"], "has no value");
    project.fails(
        &["env", "set", "COMPOSE_FILE=x"],
        "a project cannot keep it",
    );
    project.fails(&["env", "rm", "A"], "keeps no variable");
    assert_eq!(project.ok(&["env"]), "");
}

#[test]
fn changes_at_once_are_all_kept() {
    let project = Project::new(YAML, "");
    std::thread::scope(|scope| {
        for number in 0..8 {
            let project = &project;
            scope.spawn(move || project.ok(&["env", "set", &format!("V{number}=1")]));
        }
    });
    assert_eq!(project.ok(&["env"]).lines().count(), 8);
}
