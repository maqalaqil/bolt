//! Volumes of the local driver that show a folder of the host.
use std::{
    env, fs,
    os::unix::fs::{symlink, DirBuilderExt},
    path::{Path, PathBuf},
    process::Command,
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(case: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-driver-{case}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::create_dir(path.join("host")).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn imported(case: &str) -> Self {
        let s = Self::new(case);
        s.call(
            &["import", "local", &env::var("BOLT_TEST_ROOTFS").unwrap()],
            0,
        );
        s
    }

    fn call(&self, args: &[&str], code: i32) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .env("BOLT_HOME", self.0.join("store"))
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        String::from_utf8(if code == 0 { out.stdout } else { out.stderr }).unwrap()
    }

    fn volume(&self, name: &str, device: &Path, settings: &str) {
        let device = format!("device={}", device.display());
        let settings = format!("o={settings}");
        let args = [
            "volume",
            "create",
            "-o",
            "type=none",
            "-o",
            &settings,
            "--opt",
            &device,
            name,
        ];
        self.call(&args, 0);
    }

    fn shell(&self, volume: &str, script: &str, code: i32) -> String {
        let args = ["run", "-v", volume, "local", "/bin/sh", "-ec", script];
        self.call(&args, code)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn invalid_options_create_nothing() {
    let s = Sandbox::new("invalid");
    for (options, reason) in [
        (&["type=none"][..], "device"),
        (&["type=none", "o=bind", "device=here"], "absolute"),
        (&["type=none", "o=bind", "device=/proc/1"], "/proc"),
        (&["type=none", "o=bind,noexec", "device=/srv"], "noexec"),
        (&["type=tmpfs", "device=tmpfs"], "--tmpfs"),
        (&["type=ext4", "device=/dev/sda1"], "administrator"),
        (&["type=nfs", "o=rw", "device=:/a"], "addr"),
        (&["size=10m"], "quota"),
        (&["colour=red"], "colour"),
        (&["type=none", "type=none"], "duplicate"),
    ] {
        let mut args = vec!["volume", "create"];
        args.extend(options.iter().flat_map(|option| ["-o", option]));
        args.push("bad");
        let error = s.call(&args, 125);
        assert!(error.contains(reason), "{options:?}: {error}");
        assert!(!s.0.join("store/volumes/bad").exists());
        assert!(!s.0.join("store/volume-options/bad").exists());
    }
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn a_volume_shows_its_folder_and_never_deletes_it() {
    let s = Sandbox::imported("folder");
    let host = s.0.join("host");
    fs::write(host.join("input"), "from the host\n").unwrap();
    s.volume("work", &host, "bind");
    let info = s.call(&["volume", "inspect", "work"], 0);
    assert!(
        info.contains(&format!(r#""device":"{}""#, host.display())),
        "{info}"
    );
    assert_eq!(
        s.shell("work:/w", "cat /w/input; echo new >/w/output", 0),
        "from the host\n"
    );
    assert_eq!(fs::read_to_string(host.join("output")).unwrap(), "new\n");
    s.shell("work:/w:ro", "! touch /w/denied 2>/dev/null", 0);

    // The volume's own setting wins over a writable mount.
    s.volume("fixed", &host, "bind,ro");
    s.shell("fixed:/w", "! touch /w/denied 2>/dev/null", 0);

    // Creating it again keeps the options it has, as in Docker.
    s.volume("work", Path::new("/srv"), "bind");
    assert_eq!(s.shell("work:/w", "cat /w/output", 0), "new\n");

    // Part of it, without a way out through a link in the folder.
    fs::create_dir(host.join("part")).unwrap();
    fs::write(host.join("part/inner"), "deep\n").unwrap();
    symlink(&s.0, host.join("out")).unwrap();
    let part = |path: &str, code| {
        let mount = format!("src=work,dst=/w,volume-subpath={path}");
        s.call(
            &["run", "--mount", &mount, "local", "cat", "/w/inner"],
            code,
        )
    };
    assert_eq!(part("part", 0), "deep\n");
    part("out/host/part", 125);

    s.call(&["volume", "rm", "work", "fixed"], 0);
    assert!(host.join("output").exists() && host.join("part/inner").exists());
    // A new volume by that name does not inherit anything.
    s.shell("work:/w", "test -z \"$(ls /w)\"", 0);
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn an_empty_folder_is_filled_and_bad_ones_are_refused() {
    let s = Sandbox::imported("fill");
    let host = s.0.join("host");
    s.volume("empty", &host, "bind");
    // A read-only mount may come from a read-only grant, so it writes nothing.
    s.call(&["run", "-v", "empty:/etc/apk:ro", "local", "true"], 0);
    assert_eq!(fs::read_dir(&host).unwrap().count(), 0);
    s.call(&["run", "-v", "empty:/etc/apk", "local", "true"], 0);
    assert!(host.join("repositories").is_file());

    let untouched = s.0.join("untouched");
    fs::create_dir(&untouched).unwrap();
    s.volume("locked", &untouched, "bind,ro");
    s.call(&["run", "-v", "locked:/etc/apk", "local", "true"], 0);
    assert_eq!(fs::read_dir(&untouched).unwrap().count(), 0);

    let mount = format!(
        "type=volume,src=inline,dst=/w,volume-opt=type=none,volume-opt=o=bind,volume-opt=device={}",
        host.display()
    );
    s.call(
        &[
            "run",
            "--mount",
            &mount,
            "local",
            "test",
            "-f",
            "/w/repositories",
        ],
        0,
    );

    fs::write(s.0.join("file"), "").unwrap();
    symlink("/", s.0.join("root")).unwrap();
    for (name, device, reason) in [
        ("missing", s.0.join("missing"), "missing"),
        ("single", s.0.join("file"), "not a folder"),
        ("root", s.0.join("root"), "reserved"),
        ("store", s.0.join("store"), "overlaps"),
        ("above", s.0.clone(), "overlaps"),
        ("inside", s.0.join("store/volumes"), "overlaps"),
    ] {
        s.volume(name, &device, "bind");
        let error = s.shell(&format!("{name}:/w"), "true", 125);
        assert!(error.contains(reason), "{name}: {error}");
        s.call(&["volume", "rm", name], 0);
    }
    assert!(!s.0.join("missing").exists());
}

#[test]
#[ignore = "BOLT_TEST_ROOTFS=/absolute/path/alpine.tgz on Linux with mount_setattr"]
fn an_nfs_volume_needs_a_mount_of_the_host() {
    let s = Sandbox::imported("nfs");
    let args = [
        "volume",
        "create",
        "-o",
        "type=nfs",
        "-o",
        "o=addr=192.0.2.1,nfsvers=4",
        "-o",
        "device=:/export",
        "share",
    ];
    s.call(&args, 0);
    let error = s.shell("share:/w", "true", 125);
    assert!(
        error.contains("192.0.2.1:/export") && error.contains("administrator"),
        "{error}"
    );
    // BOLT_TEST_NFS=SERVER:/PATH names an export that this host has mounted.
    let Ok(export) = env::var("BOLT_TEST_NFS") else {
        return;
    };
    let device = format!("device={export}");
    s.call(
        &["volume", "create", "-o", "type=nfs", "-o", &device, "live"],
        0,
    );
    let script = "echo through >/w/bolt-nfs; cat /w/bolt-nfs; rm /w/bolt-nfs";
    assert_eq!(s.shell("live:/w", script, 0), "through\n");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn compose_declares_folders_and_labels_of_volumes() {
    let s = Sandbox::imported("compose");
    fs::write(s.0.join("host/file"), "from the host\n").unwrap();
    let project = s.0.join("compose.yaml");
    let text = r#"
name: shop
services:
  one: {image: local, command: [cat, /data/file], volumes: ["site:/data"]}
volumes:
  site:
    labels: {tier: web}
    driver_opts: {type: none, o: "bind,ro", device: ./host}
"#;
    fs::write(&project, text).unwrap();
    let up = ["compose", "-f", project.to_str().unwrap(), "up"];
    assert_eq!(s.call(&up, 0), "from the host\n");
    let found = s.call(&["volume", "inspect", "shop_site"], 0);
    let found: serde_json::Value = serde_json::from_str(&found).unwrap();
    assert_eq!(found[0]["Labels"]["tier"], "web");
    assert_eq!(
        found[0]["Options"]["device"],
        s.0.join("host").to_str().unwrap()
    );
    fs::write(&project, text.replace("type: none", "type: tmpfs")).unwrap();
    assert!(s.call(&up, 125).contains("--tmpfs"));
}

#[test]
fn prune_asks_first_and_keeps_named_volumes() {
    let s = Sandbox::new("prune");
    let anonymous = "com.docker.volume.anonymous";
    s.call(&["volume", "create", "--label", anonymous, "unnamed"], 0);
    s.call(&["volume", "create", "named"], 0);
    s.call(&["volume", "create", "--label", "keep", "kept"], 0);
    fs::write(s.0.join("store/volumes/named/data"), [1; 5000]).unwrap();
    // Standard input is empty here, so nobody agrees.
    s.call(&["volume", "prune", "--all"], 0);
    assert_eq!(s.call(&["volume", "ls"], 0), "kept\nnamed\nunnamed\n");
    assert_eq!(
        s.call(&["volume", "prune", "-f"], 0),
        "unnamed\nTotal reclaimed space: 0 bytes\n"
    );
    let found = s.call(
        &["volume", "prune", "-a", "-f", "--filter", "label!=keep"],
        0,
    );
    let size: u64 = found
        .strip_prefix("named\nTotal reclaimed space: ")
        .and_then(|rest| rest.strip_suffix(" bytes\n"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(size >= 5000, "{found}");
    assert_eq!(s.call(&["volume", "ls"], 0), "kept\n");
    s.call(&["volume", "prune", "--filter", "name=x", "-f"], 125);
}
