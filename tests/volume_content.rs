//! An empty volume receives what the image has at its target. Use an Alpine
//! fixture with one extra directory that holds every kind of entry.
use std::{
    env, fs,
    io::{Cursor, Read},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const STAGING: &str = ".bolt-copy-in-progress";

struct Store(PathBuf);

impl Store {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-content-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let store = Self(path);
        let archive = store.0.join("image.tar");
        image(&archive);
        store.run(&["import", "seeded", archive.to_str().unwrap()], 0);
        store
    }

    fn bolt(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command.env("BOLT_HOME", self.0.join("store")).args(args);
        command
    }

    fn run(&self, args: &[&str], code: i32) -> String {
        let output = self.bolt(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn shell(&self, volume: &str, script: &str) -> String {
        let args = ["run", "-v", volume, "seeded", "/bin/sh", "-ec", script];
        self.run(&args, 0)
    }

    fn volume(&self, name: &str) -> PathBuf {
        self.0.join("store/volumes").join(name)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let path = self.0.to_str().unwrap().to_owned();
        let _ = self.bolt(&["unshare", "rm", "-rf", &path]).output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image(path: &Path) {
    use tar::EntryType::{Directory, Link, Regular, Symlink};
    let source = fs::read(env::var_os("BOLT_TEST_ROOTFS").unwrap()).unwrap();
    let input: Box<dyn Read> = if source.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(&source[..]))
    } else {
        Box::new(Cursor::new(source))
    };
    let mut output = tar::Builder::new(fs::File::create(path).unwrap());
    for entry in tar::Archive::new(input).entries().unwrap() {
        let mut entry = entry.unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        output.append(&entry.header().clone(), &data[..]).unwrap();
    }
    for (name, kind, id, mode, data, link) in [
        ("seed", Directory, 70, 0o2750, "", ""),
        ("seed/config", Regular, 70, 0o640, "original\n", ""),
        ("seed/deep", Directory, 0, 0o700, "", ""),
        ("seed/deep/tool", Regular, 0, 0o4755, "#!/bin/sh\n", ""),
        ("seed/same", Link, 70, 0o640, "", "seed/config"),
        ("seed/relative", Symlink, 71, 0o777, "", "deep/tool"),
        ("seed/absolute", Symlink, 0, 0o777, "", "/etc/passwd"),
        ("hollow", Directory, 70, 0o1777, "", ""),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_uid(id);
        header.set_gid(id);
        header.set_mode(mode);
        header.set_mtime(1_000_000_000);
        header.set_size(data.len() as u64);
        if link.is_empty() {
            output
                .append_data(&mut header, name, data.as_bytes())
                .unwrap();
        } else {
            output.append_link(&mut header, name, link).unwrap();
        }
    }
    output.finish().unwrap();
}

const LIST: &str = "cd /seed && find . | sort | xargs stat -c '%n %F %u:%g %a %h %Y'";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn an_empty_volume_becomes_an_exact_copy_once() {
    let s = Store::new("exact");
    let original = s.run(&["run", "seeded", "/bin/sh", "-ec", LIST], 0);
    assert!(original.contains("./absolute symbolic link"), "{original}");
    if env::var("BOLT_TEST_USERMAP").as_deref() == Ok("1") {
        assert!(original.contains(". directory 70:70 2750"), "{original}");
        assert!(original.contains("./relative symbolic link 71:71"));
        assert!(original.contains("./deep/tool regular file 0:0 4755"));
    }
    // A volume can be created by a mount or before it. Read-only mounts and
    // read-only roots get the same content.
    s.run(&["volume", "create", "early"], 0);
    for options in [
        &["-v", "fresh:/seed"][..],
        &["-v", "early:/seed:ro"],
        &["--read-only", "--mount", "src=third,dst=/seed"],
    ] {
        let args = [&["run"], options, &["seeded", "/bin/sh", "-ec", LIST]].concat();
        assert_eq!(s.run(&args, 0), original, "{options:?}");
    }
    let script = "cat config relative; readlink absolute; test config -ef same";
    assert_eq!(
        s.shell("fresh:/seed", &format!("cd /seed; {script}")),
        "original\n#!/bin/sh\n/etc/passwd\n"
    );
    // Later containers see changes, at any target, and get nothing back.
    s.shell("fresh:/seed", "rm /seed/config; echo mine >/seed/same");
    assert_eq!(
        s.shell("fresh:/seed", "test ! -e /seed/config; cat /seed/same"),
        "mine\n"
    );
    s.shell(
        "fresh:/etc",
        "test ! -e /etc/passwd; test -x /etc/deep/tool",
    );
    // The image itself is unchanged.
    assert_eq!(
        s.run(&["run", "seeded", "/bin/sh", "-ec", LIST], 0),
        original
    );
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn options_and_existing_data_prevent_the_copy() {
    let s = Store::new("options");
    for option in ["plain:/seed:nocopy", "plain:/seed:ro,nocopy"] {
        s.shell(option, "test -z \"$(ls -A /seed)\"");
    }
    let long = "type=volume,src=plain,dst=/seed,volume-nocopy";
    s.run(
        &[
            "run",
            "--mount",
            long,
            "seeded",
            "/usr/bin/test",
            "!",
            "-e",
            "/seed/config",
        ],
        0,
    );
    fs::write(s.volume("plain").join("own"), "x").unwrap();
    s.shell("plain:/seed", "test \"$(ls -A /seed)\" = own");
    // An empty directory of the image still decides who may use the volume,
    // and a target that the image lacks is open to every container user.
    let show = "stat -c '%a' /hollow /missing";
    let args = [
        "run",
        "-v",
        "one:/hollow",
        "-v",
        "two:/missing",
        "seeded",
        "/bin/sh",
        "-ec",
        show,
    ];
    assert_eq!(s.run(&args, 0), "1777\n755\n");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&s.0.join("store/volumes")), 0o700);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn an_interrupted_copy_is_repeated_or_completed() {
    let s = Store::new("interrupted");
    let read = "cat /seed/config; test -L /seed/relative; ls -A /seed | grep -c copy || true";
    // Interrupted while copying: nothing of it may survive.
    s.run(&["volume", "create", "partial"], 0);
    let partial = s.volume("partial").join(STAGING).join("partial");
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join("config"), "half").unwrap();
    assert_eq!(s.shell("partial:/seed", read), "original\n0\n");
    // Interrupted while moving a complete copy into place.
    s.run(&["volume", "create", "moved"], 0);
    let complete = s.volume("moved").join(STAGING).join("complete");
    fs::create_dir_all(&complete).unwrap();
    fs::write(complete.join("config"), "late").unwrap();
    fs::write(complete.join("other"), "kept\n").unwrap();
    fs::write(s.volume("moved").join("config"), "first\n").unwrap();
    assert_eq!(
        s.shell("moved:/seed", "cat /seed/config /seed/other; ls -A /seed"),
        "first\nkept\nconfig\nother\n"
    );
    // Data written by others wins over an unfinished copy.
    s.run(&["volume", "create", "used"], 0);
    fs::create_dir_all(s.volume("used").join(STAGING).join("partial")).unwrap();
    fs::write(s.volume("used").join("own"), "").unwrap();
    assert_eq!(s.shell("used:/seed", "ls -A /seed"), "own\n");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn planted_links_do_not_redirect_the_copy() {
    let s = Store::new("planted");
    let outside = s.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("precious"), "x").unwrap();
    // A link in the place of the copy directory is data like any other.
    s.run(&["volume", "create", "link"], 0);
    symlink(&outside, s.volume("link").join(STAGING)).unwrap();
    s.shell("link:/seed", "test ! -e /seed/config");
    // Links inside it are removed or refused, never followed.
    for (name, inner) in [("a", "partial"), ("b", "complete")] {
        s.run(&["volume", "create", name], 0);
        let staging = s.volume(name).join(STAGING);
        fs::create_dir(&staging).unwrap();
        symlink(&outside, staging.join(inner)).unwrap();
        assert_eq!(
            s.shell(&format!("{name}:/seed"), "cat /seed/config"),
            "original\n"
        );
    }
    let left: Vec<_> = fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["precious"]);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn compose_fills_volumes_unless_told_otherwise() {
    let s = Store::new("compose");
    let project = s.0.join("compose.yaml");
    let text = r#"
services:
  copied: {image: seeded, command: [cat, /seed/config], volumes: ["copied:/seed"]}
  short: {image: seeded, command: [ls, -A, /seed], volumes: ["short:/seed:nocopy"]}
  long:
    image: seeded
    command: [ls, -A, /seed]
    volumes: [{type: volume, source: long, target: /seed, volume: {nocopy: true}}]
  anonymous: {image: seeded, command: [cat, /seed/config], volumes: [/seed]}
  memory:
    image: seeded
    command: [sh, -ec, "stat -c %a /seed /long /text; df -k /seed /long | awk '{print $2}'; ls -A /seed"]
    tmpfs: "/seed:size=1m,mode=700"
    volumes:
      - {type: tmpfs, target: /long, tmpfs: {size: 2m, mode: 0o750}}
      - {type: tmpfs, target: /text, tmpfs: {mode: "0711"}}
  part:
    image: seeded
    command: [cat, /part/tool]
    depends_on: {copied: {condition: service_completed_successfully}}
    volumes: [{type: volume, source: copied, target: /part, volume: {subpath: deep}}]
volumes: {copied: {}, short: {}, long: {}}
"#;
    fs::write(&project, text).unwrap();
    let output = s.run(&["compose", "-f", project.to_str().unwrap(), "up"], 0);
    assert_eq!(
        output,
        "original\noriginal\n700\n750\n711\n1K-blocks\n1024\n2048\n#!/bin/sh\n"
    );
    // The anonymous one is gone.
    assert_eq!(s.run(&["volume", "ls"], 0).lines().count(), 3);
    // A missing folder is made unless the file says otherwise, and its name
    // can hold the characters that separate options.
    for (option, code) in [("false", 125), ("true", 0)] {
        let text = format!(
            "services: {{one: {{image: seeded, command: ['true'], volumes: [{{type: bind, \
             source: './new, a:b', target: /n, bind: {{create_host_path: {option}}}}}]}}}}"
        );
        fs::write(&project, text).unwrap();
        s.run(&["compose", "-f", project.to_str().unwrap(), "up"], code);
        assert_eq!(s.0.join("new, a:b").is_dir(), code == 0);
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn containers_starting_together_all_see_the_complete_copy() {
    let s = Store::new("together");
    for round in 0..10 {
        let volume = format!("shared{round}:/seed");
        let script = "cat /seed/config; test -L /seed/relative; test -x /seed/deep/tool";
        let jobs: Vec<_> = (0..8)
            .map(|_| {
                s.bolt(&["run", "-v", &volume, "seeded", "/bin/sh", "-ec", script])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for job in jobs {
            let output = job.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, b"original\n");
        }
        // The volume has the image's owner now, so look from the inside.
        let script = format!("test ! -e /seed/{STAGING}; stat -c %h /seed/config");
        assert_eq!(s.shell(&volume, &script), "2\n");
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS on Linux with mount_setattr"]
fn volumes_of_an_image_are_writable_and_disappear_with_the_job() {
    let s = Store::new("declared");
    let tags = s.0.join("store/tags");
    let root = fs::read_to_string(tags.join("seeded")).unwrap();
    let record = format!(
        r#"{{"version":1,"rootfs":"{}","config":{{"Entrypoint":[],"Cmd":[],"Env":[],"WorkingDir":"","User":"","Metadata":{{"Volumes":["/seed"]}}}}}}"#,
        root.trim()
    );
    fs::write(tags.join("declared"), record).unwrap();
    let script = "cat /seed/config; echo new >/seed/file; grep -c ' /seed ' /proc/self/mountinfo; ! touch /file";
    let args = ["run", "--read-only", "declared", "/bin/sh", "-ec", script];
    assert_eq!(s.run(&args, 0), "original\n1\n");
    assert_eq!(s.run(&["volume", "ls"], 0), "");
    // A mount of the user's own takes its place.
    let args = [
        "run",
        "-v",
        "own:/seed",
        "declared",
        "/bin/sh",
        "-ec",
        "echo kept >/seed/file",
    ];
    s.run(&args, 0);
    assert_eq!(s.run(&["volume", "ls"], 0), "own\n");
    assert_eq!(s.shell("own:/w", "cat /w/file"), "kept\n");
    // Snapshots and pools have no volumes. Files belong to the new image.
    s.run(
        &[
            "snapshot",
            "declared",
            "saved",
            "/bin/sh",
            "-ec",
            "echo image >/seed/file",
        ],
        0,
    );
    assert_eq!(
        s.run(&["run", "saved", "/bin/cat", "/seed/file"], 0),
        "image\n"
    );
    assert_eq!(s.run(&["volume", "ls"], 0), "own\n");
}
