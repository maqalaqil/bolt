//! Verify the external buildctl contract without needing a daemon in normal CI.
//! The optional live test builds an offline image and runs it through Bolt.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::{symlink, DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Output},
};

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("bolt-build-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::create_dir(root.join("app source")).unwrap();
        fs::write(root.join("app source/Dockerfile"), "FROM scratch\n").unwrap();
        Self(root)
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bolt"));
        cmd.current_dir(&self.0)
            .env("BOLT_HOME", self.0.join("store"));
        cmd
    }

    fn build(&self, args: &[&str]) -> Command {
        let mut cmd = self.cli();
        cmd.env("PATH", &self.0).arg("build").args(args);
        cmd
    }

    fn helper(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }

    fn layer(&self) {
        let root = self.0.join("root");
        for folder in ["bin", "dev", "proc", "tmp"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("built"), "yes").unwrap();
        let mut layer = tar::Builder::new(File::create(self.0.join("root.tar")).unwrap());
        layer.append_dir_all(".", &root).unwrap();
        layer.finish().unwrap();
    }

    fn inspect(&self, tag: &str) -> Value {
        let out = self.cli().args(["image", "inspect", tag]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn check_cleanup(&self) {
        for entry in fs::read_dir(self.0.join("store")).unwrap() {
            assert!(!entry
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".pull-"));
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ok(out: Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn reject_bad_requests_before_contacting_the_builder() {
    let p = Project::new("invalid");
    p.helper("buildctl", "> called");
    symlink("app source/Dockerfile", p.0.join("link")).unwrap();
    for args in [
        &["app source"][..],
        &["-t", "demo", "-t", "bad/Name", "app source"],
        &["-t", "bad/Name", "app source"],
        &["-t", "demo", "app source", "--push"],
        &["--tag=demo", "app source", "--build-arg", "=x"],
        &["--tag=demo", "app source", "--build-arg", "bad.key=1"],
        &["--tag=demo", "app source", "--target="],
        &["--tag=demo", "app source", "--pull="],
        &["--tag=demo", "app source", "--pull=always"],
        &["--tag=demo", "app source", "--no-cache=off"],
        &["--tag=demo", "--pull", "false", "app source"],
        &["--tag=demo", "app source", "app source"],
        &["-t", "demo", "-f", "link", "app source"],
        &["-t", "demo", "-f", "missing", "app source"],
        &["-t", "demo", "-f", "app source/Dockerfile", "."],
    ] {
        let out = p.build(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{args:?}: {out:?}");
        assert!(!p.0.join("called").exists(), "{args:?}");
    }
}

#[test]
fn base_image_resolution_and_build_cache_are_independent() {
    let p = Project::new("pull");
    p.helper("buildctl", r#"printf '%s\n' "$@" > arguments; exit 23"#);
    for (flags, pull, no_cache) in [
        (&[][..], false, false),
        (&["--pull"], true, false),
        (&["--pull=false", "--no-cache"], false, true),
        (&["--pull=1", "--pull=true", "--no-cache=TRUE"], true, true),
        (
            &["--pull", "--pull=0", "--no-cache", "--no-cache=false"],
            false,
            false,
        ),
    ] {
        let out = p
            .build(&["-t", "demo"])
            .args(flags)
            .arg("app source")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{flags:?}: {out:?}");
        let actual = fs::read_to_string(p.0.join("arguments")).unwrap();
        let args = actual.lines().collect::<Vec<_>>();
        assert_eq!(
            args.windows(2)
                .filter(|pair| *pair == ["--opt", "image-resolve-mode=pull"])
                .count(),
            usize::from(pull),
            "{flags:?}: {args:?}"
        );
        assert_eq!(
            args.iter().filter(|&&s| s == "--no-cache").count(),
            usize::from(no_cache)
        );
        fs::remove_file(p.0.join("arguments")).unwrap();
        p.check_cleanup();
    }
}

#[test]
fn buildkit_receives_one_stage_filter_without_disabling_all_caching() {
    let p = Project::new("stage-filter");
    p.helper("buildctl", r#"printf '%s\n' "$@" > arguments; exit 23"#);
    // The empty scratch target forces a late fallback from Bolt's own
    // builder. A registry cache forces an early fallback during planning.
    fs::write(
        p.0.join("app source/Dockerfile"),
        "FROM scratch AS package\n",
    )
    .unwrap();
    let cache = "--cache-from=example.invalid/app:cache";
    let args = [
        "-t",
        "demo",
        "--target=package",
        "--no-cache-filter",
        "Package,test",
        "--no-cache-filter=lint,test",
        "app source",
    ];
    for mode in [
        &["--builder=buildkit"][..],
        &["--builder=auto"],
        &["--builder=auto", cache],
    ] {
        let out = p.build(mode).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{mode:?}: {out:?}");
        let path = p.0.join("arguments");
        let actual = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        let passed: Vec<_> = actual.lines().collect();
        assert!(!passed.contains(&"--no-cache"), "{passed:?}");
        assert_eq!(
            passed
                .iter()
                .filter(|arg| arg.starts_with("no-cache="))
                .count(),
            1
        );
        for option in ["target=package", "no-cache=lint,package,test"] {
            assert!(
                passed.windows(2).any(|pair| pair == ["--opt", option]),
                "{mode:?}: {passed:?}"
            );
        }
        assert_eq!(
            passed.windows(2).any(|pair| {
                pair == [
                    "--import-cache",
                    "type=registry,ref=example.invalid/app:cache",
                ]
            }),
            mode.contains(&cache)
        );
        p.check_cleanup();
    }
    // A native-only request must never silently invoke the external helper.
    let out = p
        .build(&["--builder=native", cache])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(!p.0.join("arguments").exists());
    p.check_cleanup();
}

#[test]
fn compose_build_overrides_only_the_requested_builds_and_checks_them_before_start() {
    let p = Project::new("compose-flags");
    p.helper("buildctl", r#"printf '%s\n' "$@" > arguments; exit 23"#);
    ok(p.cli()
        .args(["builder", "use", "buildkit"])
        .output()
        .unwrap());
    fs::write(p.0.join(".env"), "BOLT_TEST_RELEASE_NAME=v2\n").unwrap();
    fs::write(
        p.0.join("compose.yaml"),
        r#"
name: demo
services:
  app:
    image: app
    build:
      context: ./app source
      args: {MODE: yaml}
  other:
    image: other
    build:
      context: ./app source
      no_cache_filter: [package]
"#,
    )
    .unwrap();
    let compose = |args: &[&str]| {
        let out = p
            .cli()
            .env("PATH", &p.0)
            .env_remove("BOLT_TEST_RELEASE_NAME")
            .args(["compose", "build"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        out
    };
    let arguments = p.0.join("arguments");
    // The second service conflicts with the command. No service may start.
    let refused = compose(&["--no-cache"]);
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--no-cache-filter"),
        "{refused:?}"
    );
    assert!(!arguments.exists());
    compose(&[
        "--pull",
        "app",
        "--no-cache",
        "--build-arg=MODE=ci",
        "--build-arg",
        "BOLT_TEST_RELEASE_NAME",
    ]);
    let passed = fs::read_to_string(&arguments).unwrap();
    let args: Vec<_> = passed.lines().collect();
    assert!(args.contains(&"--no-cache"));
    for option in [
        "image-resolve-mode=pull",
        "build-arg:MODE=ci",
        "build-arg:BOLT_TEST_RELEASE_NAME=v2",
    ] {
        assert!(
            args.windows(2).any(|pair| pair == ["--opt", option]),
            "{passed}"
        );
    }
    assert!(!passed.contains("MODE=yaml"));
    fs::remove_file(&arguments).unwrap();
    compose(&["app"]);
    let normal = fs::read_to_string(arguments).unwrap();
    assert!(normal.contains("build-arg:MODE=yaml"));
    assert!(!normal.contains("image-resolve-mode=pull") && !normal.contains("--no-cache"));
    p.check_cleanup();
}

fn preview(p: &Project, args: &[&str]) -> Output {
    p.cli()
        .env_clear()
        .env("BOLT_HOME", p.0.join("store"))
        .env("PATH", &p.0)
        .env("VERSION", "from-shell")
        .args(["compose", "build", "--print"])
        .args(args)
        .output()
        .unwrap()
}

fn bake(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn compose_build_print_matches_the_selected_bake_plan_without_a_builder() {
    let p = Project::new("preview");
    p.helper("buildctl", "> called; exit 23");
    fs::write(p.0.join(".env"), "VERSION=from-file\nFILE_ONLY=v3\n").unwrap();
    fs::write(
        p.0.join("compose.yaml"),
        r#"
name: sample
services:
  app:
    image: app
    build:
      context: ./app source
      args: {MODE: yaml, MISSING: from-yaml, KEEP: "yes", VERSION: from-yaml}
  other:
    build: {context: ./other, pull: true, no_cache: true}
  db:
    image: db
"#,
    )
    .unwrap();
    let plan = bake(preview(
        &p,
        &[
            "--no-cache",
            "--pull",
            "app",
            "--build-arg",
            "MODE=first",
            "--build-arg=MODE=second=value",
            "--build-arg",
            "VERSION",
            "--build-arg",
            "FILE_ONLY",
            "--build-arg",
            "EMPTY=",
            "--build-arg",
            "MISSING",
        ],
    ));
    let context = p.0.canonicalize().unwrap().join("app source");
    assert_eq!(
        plan,
        json!({
            "group":{"default":{"targets":["app"]}},
            "target":{"app":{
                "context":context, "dockerfile":context.join("Dockerfile"),
                "args":{"EMPTY":"","FILE_ONLY":"v3","KEEP":"yes","MODE":"second=value","VERSION":"from-shell"},
                "labels":{"com.docker.compose.project":"sample","com.docker.compose.service":"app",
                    "com.docker.compose.version":env!("CARGO_PKG_VERSION")},
                "tags":["app"], "pull":true, "no-cache":true, "output":["type=docker"]
            }}
        })
    );
    let all = bake(preview(&p, &["--no-cache=false", "--pull=false"]));
    assert_eq!(all["group"]["default"]["targets"], json!(["app", "other"]));
    assert_eq!(all["target"]["app"]["args"]["MODE"], "yaml");
    assert!(all["target"]["app"].get("pull").is_none());
    assert_eq!(all["target"]["other"]["pull"], true);
    assert_eq!(all["target"]["other"]["no-cache"], true);
    assert_eq!(all["target"]["other"]["tags"], json!(["sample-other"]));
    let skipped = preview(&p, &["db"]);
    assert!(skipped.status.success() && skipped.stdout.is_empty());
    assert!(!p.0.join("called").exists() && !p.0.join("store").exists());
}

#[test]
fn compose_preview_follows_build_contexts_without_reading_secrets_or_runtime_files() {
    let p = Project::new("contexts");
    fs::write(
        p.0.join("compose.yaml"),
        r#"
name: sample
services:
  app:
    env_file: missing.env
    depends_on: [db]
    build:
      dockerfile_inline: FROM scratch
      additional_contexts: {base: "service:base.img"}
      secrets: [{source: token, target: private}, key]
      ssh: [default]
      no_cache_filter: [Package, lint]
  base.img:
    build:
      context: ./base
      additional_contexts: {lib: "service:lib"}
  lib: {build: ./lib}
  db: {build: ./db}
secrets:
  token: {file: missing.token}
  key: {environment: MISSING_KEY}
"#,
    )
    .unwrap();
    let plan = bake(preview(&p, &["app", "--build-arg", "MODE=dev"]));
    assert_eq!(
        plan["group"]["default"]["targets"],
        json!(["app", "base_img", "lib"])
    );
    let targets = &plan["target"];
    let app = &targets["app"];
    assert_eq!(app["contexts"]["base"], "target:base_img");
    assert_eq!(targets["base_img"]["contexts"]["lib"], "target:lib");
    assert_eq!(targets["lib"]["args"]["MODE"], "dev");
    assert_eq!(app["dockerfile-inline"], "FROM scratch");
    assert!(app.get("dockerfile").is_none());
    assert_eq!(app["no-cache-filter"], json!(["lint", "package"]));
    let root = p.0.canonicalize().unwrap();
    assert_eq!(
        app["secret"],
        json!([
            format!("id=private,type=file,src={}/missing.token", root.display()),
            "id=key,type=env,env=MISSING_KEY"
        ])
    );
    assert_eq!(app["ssh"], json!(["default"]));
}

#[test]
fn compose_preview_refuses_unsafe_or_invalid_plans_without_partial_output() {
    let p = Project::new("preview-errors");
    fs::write(
        p.0.join("compose.yaml"),
        r#"
name: sample
services:
  ok: {build: .}
  bad: {build: {secrets: [token]}}
  app: {build: {no_cache_filter: [package]}}
  a.b: {build: .}
  a_b: {build: .}
secrets:
  token: {content: do-not-print-this}
"#,
    )
    .unwrap();
    for (args, reason) in [
        (&["ok", "unknown"][..], "no such service"),
        (&["ok", "bad"], "inline build secrets"),
        (&["ok", "app", "--no-cache"], "--no-cache-filter"),
        (&["a.b", "a_b"], "duplicate Bake target"),
    ] {
        let out = preview(&p, args);
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("do-not-print-this"));
    }
}

#[test]
fn failed_build_or_validation_keeps_old_image_and_cleans_scratch() {
    let p = Project::new("failed");
    p.layer();
    ok(p.cli()
        .args(["import", "demo", "root.tar"])
        .output()
        .unwrap());
    let old = p.inspect("demo");
    p.helper("buildctl", "echo incomplete; exit 23");
    let args = ["-t", "demo", "app source"];
    for validation in [false, true] {
        if validation {
            p.helper("buildctl", "echo malformed");
        }
        let out = p.build(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        let error = String::from_utf8(out.stderr).unwrap();
        assert_eq!(error.contains("archive"), validation, "{error}");
        assert_eq!(p.inspect("demo"), old);
        p.check_cleanup();
    }
}

#[test]
fn buildkit_can_give_files_instead_of_an_image() {
    let p = Project::new("output");
    p.layer();
    p.helper(
        "buildctl",
        "printf '%s\\n' \"$@\" > arguments; /bin/cat root.tar",
    );
    ok(p.build(&["--builder=buildkit", "-o", "out", "app source"])
        .output()
        .unwrap());
    assert_eq!(fs::read(p.0.join("out/built")).unwrap(), b"yes");
    let arguments = fs::read_to_string(p.0.join("arguments")).unwrap();
    assert!(arguments.ends_with("--output\ntype=tar\n"), "{arguments}");
    p.check_cleanup();
}

#[test]
fn passes_explicit_options_and_publishes_after_validation() {
    let p = Project::new("success");
    p.helper(
        "buildctl",
        r#"
printf '%s\n' "$@" > arguments
for arg in "$@"; do
    case "$arg" in
        dockerfile=*) dir=${arg#dockerfile=} ;;
    esac
done
[ "$(/bin/cat "$dir/Dockerfile")" = "FROM scratch AS final" ]
[ "$(/bin/cat "$dir/Dockerfile.dockerignore")" = "private" ]
[ ! -e "$dir/private" ]
/bin/cat image.tar"#,
    );
    fs::write(p.0.join("private"), "keep separate").unwrap();
    fs::write(p.0.join("Customfile"), "FROM scratch AS final").unwrap();
    fs::write(p.0.join("Customfile.dockerignore"), "private").unwrap();
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    p.layer();
    let layer = fs::read(p.0.join("root.tar")).unwrap();
    let mut image = tar::Builder::new(File::create(p.0.join("image.tar")).unwrap());
    for (name, text) in [
        (
            "manifest.json",
            r#"[{"Config":"config.json","Layers":["layer.tar"]}]"#.to_string(),
        ),
        (
            "config.json",
            json!({
                "os": "linux", "architecture": arch,
                "config": {"Entrypoint": ["/bin/cat"], "Cmd": ["/built"], "WorkingDir": "/tmp"},
                "rootfs": {"diff_ids": [format!("sha256:{:x}", Sha256::digest(&layer))]}
            })
            .to_string(),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_cksum();
        image
            .append_data(&mut header, name, text.as_bytes())
            .unwrap();
    }
    image
        .append_path_with_name(p.0.join("root.tar"), "layer.tar")
        .unwrap();
    image.finish().unwrap();
    ok(p.cli()
        .args(["pull", "--lazy", "invalid.invalid/source", "demo:v1"])
        .output()
        .unwrap());
    ok(p.build(&[
        "--tag=demo:v1",
        "-f",
        "Customfile",
        "--pull",
        "--no-cache",
        "--target",
        "final",
        "--build-arg=ONE=a,b",
        "--build-arg",
        "TWO=space = $(echo data)",
        "app source",
    ])
    .output()
    .unwrap());
    let actual = fs::read_to_string(p.0.join("arguments")).unwrap();
    let args = actual.lines().collect::<Vec<_>>();
    assert_eq!(
        &args[..5],
        &[
            "build",
            "--frontend",
            "dockerfile.v0",
            "--local",
            &format!(
                "context={}",
                p.0.join("app source").canonicalize().unwrap().display()
            )
        ]
    );
    assert_eq!(args[5], "--local");
    assert!(args[6].starts_with("dockerfile="));
    assert_eq!(
        &args[7..],
        &[
            "--opt",
            &format!("platform=linux/{arch}"),
            "--opt",
            "build-arg:ONE=a,b",
            "--opt",
            "build-arg:TWO=space = $(echo data)",
            "--opt",
            "target=final",
            "--opt",
            "image-resolve-mode=pull",
            "--no-cache",
            "--output",
            "type=docker,name=bolt-build:local"
        ]
    );
    assert!(!p.0.join("store/pending/demo:v1").exists());
    let image = p.inspect("demo:v1");
    assert_eq!(image["Config"]["Entrypoint"], json!(["/bin/cat"]));
    assert_eq!(image["Config"]["Cmd"], json!(["/built"]));
    assert_eq!(image["Config"]["WorkingDir"], "/tmp");
    let digest = image["BoltRootFSDigest"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap();
    assert_eq!(
        fs::read_to_string(p.0.join("store/images").join(digest).join("built")).unwrap(),
        "yes"
    );
    p.check_cleanup();
}

#[test]
#[ignore = "Set BOLT_TEST_BUILDKIT=1 with a trusted buildkitd, buildctl and native BOLT_TEST_ROOTFS"]
fn build_and_run_real_dockerfile_offline() {
    if std::env::var("BOLT_TEST_BUILDKIT").as_deref() != Ok("1") {
        eprintln!("skipping the live BuildKit check, set BOLT_TEST_BUILDKIT=1 to enable it");
        return;
    }
    let p = Project::new("live");
    let context = p.0.join("app source");
    fs::copy(
        std::env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS"),
        context.join("rootfs.tar"),
    )
    .unwrap();
    fs::write(context.join("hidden"), "omit").unwrap();
    fs::write(context.join(".dockerignore"), "hidden\n").unwrap();
    fs::write(
        context.join("Dockerfile"),
        r#"FROM scratch AS app
ADD rootfs.tar /
ARG MESSAGE
COPY . /input/
RUN test ! -e /input/hidden && printf '%s' "$MESSAGE" >/input/built
WORKDIR /input
ENV PREFIX=default
ENTRYPOINT ["/bin/sh", "-ec", "printf '%s ' \"$PREFIX\"; cat \"$1\"", "app"]
CMD ["built"]
FROM scratch AS other
"#,
    )
    .unwrap();
    ok(p.cli()
        .args([
            "build",
            "-t",
            "demo",
            "--target",
            "app",
            "--build-arg",
            "MESSAGE=hello bolt",
            "--no-cache",
            "app source",
        ])
        .output()
        .unwrap());
    for (args, expected) in [
        (&["run", "--read-only", "demo"][..], "default hello bolt"),
        (
            &[
                "run",
                "--read-only",
                "-e",
                "PREFIX=override",
                "-w",
                "/",
                "demo",
                "input/built",
            ],
            "override hello bolt",
        ),
    ] {
        let job = p.cli().args(args).output().unwrap();
        assert_eq!(job.stdout, expected.as_bytes(), "{job:?}");
        ok(job);
    }
    p.check_cleanup();
}

#[test]
#[ignore = "Set BOLT_TEST_BUILDKIT_ARCHIVE to the pinned release, BOLT_TEST_ROOTFS and BOLT_TEST_USERMAP=1"]
fn managed_buildkit_starts_builds_and_stops() {
    let Some(archive) = std::env::var_os("BOLT_TEST_BUILDKIT_ARCHIVE") else {
        eprintln!("skipping, set BOLT_TEST_BUILDKIT_ARCHIVE to a BuildKit release");
        return;
    };
    let done = |out: Output| {
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let p = Project::new("managed");
    let context = p.0.join("app source");
    let rootfs = std::env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    fs::copy(rootfs, context.join("rootfs.tar")).unwrap();
    fs::write(
        context.join("Dockerfile"),
        "FROM scratch\nADD rootfs.tar /\nRUN id -u > /id; chown 5:6 /id; ! (echo h > /proc/sysrq-trigger) 2> /dev/null\n",
    )
    .unwrap();
    let bolt = |args: &[&str]| p.cli().args(args).output().unwrap();
    let wrong = p.0.join("wrong.tar.gz");
    fs::write(&wrong, "x").unwrap();
    assert!(!bolt(&["builder", "install", "wrong.tar.gz"])
        .status
        .success());
    done(
        p.cli()
            .args(["builder", "install"])
            .arg(archive)
            .output()
            .unwrap(),
    );
    let build = || {
        let args = ["build", "--builder", "buildkit", "-t", "demo", "app source"];
        done(
            p.cli()
                .env_remove("BUILDKIT_HOST")
                .args(args)
                .output()
                .unwrap(),
        );
    };
    build();
    let shown = done(bolt(&[
        "run",
        "demo",
        "/bin/sh",
        "-c",
        "cat /id; stat -c %u:%g /id",
    ]));
    assert_eq!(shown, "0\n5:6\n");
    let status = |expected: &str| {
        let text = done(bolt(&["builder", "status"]));
        assert!(text.contains(expected), "{text}");
    };
    status("running");
    done(bolt(&["builder", "stop"]));
    status("stopped");
    build();
    done(bolt(&["builder", "stop"]));
    done(bolt(&["unshare", "rm", "-rf", "store/builder"]));
}

#[test]
fn a_saved_builder_choice_applies_until_an_option_overrides_it() {
    let p = Project::new("choice");
    p.helper("buildctl", "echo called >> calls; exit 23");
    let builder = |args: &[&str]| {
        let out = p.cli().arg("builder").args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let calls = || {
        fs::read_to_string(p.0.join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    // Bolt's own engine refuses this empty image, so its message shows
    // which builder ran.
    let native = |args: &[&str]| {
        let out = p.build(args).output().unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("an image without files"), "{out:?}");
    };
    assert!(builder(&["status"]).contains("bolt build uses: auto"));
    assert!(!p
        .cli()
        .args(["builder", "use", "forge"])
        .output()
        .unwrap()
        .status
        .success());

    assert_eq!(builder(&["use", "buildkit"]), "bolt build uses: buildkit\n");
    assert!(builder(&["status"]).contains("bolt build uses: buildkit"));
    let out = p.build(&["-t", "demo", "app source"]).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(calls(), 1, "the saved choice hands the build to BuildKit");
    native(&["--builder", "native", "-t", "demo", "app source"]);
    assert_eq!(calls(), 1, "--builder overrides the saved choice");

    builder(&["use", "native"]);
    native(&["-t", "demo", "app source"]);
    assert_eq!(calls(), 1);
    let out = p
        .build(&["--builder=buildkit", "-t", "demo", "app source"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(calls(), 2);
}
