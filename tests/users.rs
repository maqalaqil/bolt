//! Service images start as root, prepare their data and then switch to an
//! account of their own. Build one from the Alpine fixture and check that its
//! identities and file ownership survive every way Bolt can store or join it.
use std::{
    env, fs,
    io::{Cursor, Read},
    path::PathBuf,
    process::{Command, Output},
};

const ENTRYPOINT: &str = r#"#!/bin/sh
set -e
chown -R service:data /var/lib/service
exec su service -s /bin/sh -c 'echo saved >/var/lib/service/new; exec "$0" "$@"' -- "$@"
"#;

struct Store(PathBuf);

impl Store {
    /// Return nothing on a host that has no subordinate IDs for this account.
    fn new(name: &str) -> Option<Self> {
        Self::inside(env::temp_dir(), name)
    }

    fn inside(parent: PathBuf, name: &str) -> Option<Self> {
        if env::var("BOLT_TEST_USERMAP").as_deref() != Ok("1") {
            return None;
        }
        let path = parent.join(format!("bolt-users-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let store = Self(path);
        let archive = store.0.join("service.tar");
        service_image(&archive);
        store.ok(&["import", "service", archive.to_str().unwrap()]);
        Some(store)
    }

    fn bolt(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bolt"));
        command
            .env("BOLT_HOME", self.0.join("store"))
            .current_dir(&self.0)
            .args(args);
        command
    }

    fn ok(&self, args: &[&str]) -> String {
        let output = self.bolt(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn fails(&self, args: &[&str], message: &str) {
        let output = self.bolt(args).output().unwrap();
        assert_failed(&output, message);
    }
}

fn assert_failed(output: &Output, message: &str) {
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(125), "{output:?}");
    assert!(error.contains(message), "{error}");
}

impl Drop for Store {
    fn drop(&mut self) {
        // Files of mapped users belong to subordinate IDs on the host.
        let path = self.0.to_str().unwrap().to_owned();
        let _ = self.bolt(&["stop", "-t", "0", "app"]).output();
        let _ = self.bolt(&["unshare", "rm", "-rf", &path]).output();
    }
}

fn service_image(path: &PathBuf) {
    let source = fs::read(env::var_os("BOLT_TEST_ROOTFS").unwrap()).unwrap();
    let input: Box<dyn Read> = if source.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::MultiGzDecoder::new(&source[..]))
    } else {
        Box::new(Cursor::new(source))
    };
    let mut output = tar::Builder::new(fs::File::create(path).unwrap());
    let mut reader = Vec::new();
    for entry in tar::Archive::new(input).entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        for (file, line) in [
            ("etc/passwd", "service:x:70:71::/var/lib/service:/bin/sh\n"),
            ("etc/group", "data:x:71:\nmedia:x:72:service\n"),
        ] {
            if name.ends_with(file) {
                data.extend_from_slice(line.as_bytes());
            }
        }
        if name.ends_with("usr/bin/iconv") {
            reader.clone_from(&data);
        }
        let mut header = entry.header().clone();
        header.set_size(data.len() as u64);
        header.set_cksum();
        output.append(&header, &data[..]).unwrap();
    }
    for (name, kind, (uid, gid), mode, data) in [
        (
            "var/lib/service",
            tar::EntryType::Directory,
            (70, 71),
            0o2750,
            "",
        ),
        (
            "var/lib/service/seed",
            tar::EntryType::Regular,
            (70, 71),
            0o600,
            "seed\n",
        ),
        (
            "entrypoint",
            tar::EntryType::Regular,
            (0, 0),
            0o755,
            ENTRYPOINT,
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_uid(uid);
        header.set_gid(gid);
        header.set_mode(mode);
        header.set_size(data.len() as u64);
        output
            .append_data(&mut header, name, data.as_bytes())
            .unwrap();
    }
    // Three copies of a program that prints a file. One runs as its owner and
    // one carries CAP_DAC_OVERRIDE, encoded as Linux and other tools store it.
    assert!(!reader.is_empty(), "the fixture has no iconv program");
    let capability = [1u32 | 0x0200_0000, 1 << 1, 0, 0, 0].map(u32::to_le_bytes);
    for (name, mode) in [("plain", 0o755), ("setuid", 0o4755), ("capable", 0o755)] {
        if name == "capable" {
            let value = capability.concat();
            output
                .append_pax_extensions([("SCHILY.xattr.security.capability", &value[..])])
                .unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mode(mode);
        header.set_size(reader.len() as u64);
        output.append_data(&mut header, name, &reader[..]).unwrap();
    }
    output.finish().unwrap();
}

const LIST: &str = "cd /var/lib/service && stat -c '%n %u:%g %a' . *";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn read_only_jobs_run_from_a_store_without_set_user_id() {
    // Distributions mount this folder with nosuid, and any user can write to it.
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap();
    let mut entries = mounts
        .lines()
        .map(|line| line.split(' ').collect::<Vec<_>>());
    if !entries.any(|e| e[1] == "/dev/shm" && e[3].split(',').any(|option| option == "nosuid")) {
        return;
    }
    let Some(store) = Store::inside("/dev/shm".into(), "nosuid") else {
        return;
    };
    let script = "id -u; ! touch /new 2>/dev/null && echo kept";
    let output = store.ok(&["run", "--read-only", "service", "/bin/sh", "-c", script]);
    assert_eq!(output, "0\nkept\n");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn a_root_entrypoint_prepares_data_and_drops_to_its_service_user() {
    let Some(store) = Store::new("entrypoint") else {
        return;
    };
    let prefix = ["run", "service", "/entrypoint"];
    assert_eq!(
        store.ok(&[&prefix[..], &["id"]].concat()),
        "uid=70(service) gid=71(data) groups=71(data),72(media)\n"
    );
    // The service user owns its data but has no way back to root.
    let check = r#"
        test "$(cat /var/lib/service/seed /var/lib/service/new)" = "$(printf 'seed\nsaved')"
        ! touch /etc/blocked 2>/dev/null || exit 3
        grep -q '^CapEff:[[:space:]]*0000000000000000$' /proc/self/status
    "#;
    store.ok(&[&prefix[..], &["sh", "-ec", check]].concat());
    // A fresh container starts from the unchanged image again.
    assert_eq!(
        store.ok(&["run", "service", "sh", "-c", LIST]),
        ". 70:71 2750\nseed 70:71 600\n"
    );
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn names_and_groups_come_from_the_image() {
    let Some(store) = Store::new("names") else {
        return;
    };
    for (options, expected) in [
        (&["-u", "service"][..], "70:71:71 72:/var/lib/service"),
        (&["-u", "70"], "70:71:71 72:/var/lib/service"),
        (&["-u", "service:media"], "70:72:72:/var/lib/service"),
        (&["-u", "1234"], "1234:0:0:/"),
        (&["-u", "1234:5678"], "1234:5678:5678:/"),
        (
            &["-u", "70:71", "--group-add", "media", "--group-add=90"],
            "70:71:71 72 90:/var/lib/service",
        ),
    ] {
        let show = r#"echo "$(id -u):$(id -g):$(id -G):$HOME""#;
        let args = [&["run"], options, &["service", "sh", "-c", show]].concat();
        assert_eq!(store.ok(&args), format!("{expected}\n"), "{options:?}");
    }
    store.fails(
        &["run", "-u", "nobody-here", "service", "id"],
        "unable to find user nobody-here",
    );
    store.fails(
        &["run", "--group-add", "absent", "service", "id"],
        "unable to find group absent",
    );
    store.fails(&["run", "-u", "70000", "service", "id"], "at most 65536");
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn exec_can_select_another_user_in_the_same_container() {
    let Some(store) = Store::new("exec") else {
        return;
    };
    store.ok(&[
        "run", "-d", "--name", "app", "-u", "service", "service", "sleep", "60",
    ]);
    for (user, expected) in [
        (None, "70\n"),
        (Some("root"), "0\n"),
        (Some("1234:5678"), "1234\n"),
        (Some("nobody"), "65534\n"),
    ] {
        let option = user.map_or(vec![], |user| vec!["--user", user]);
        let args = [&["exec"], &option[..], &["app", "id", "-u"]].concat();
        assert_eq!(store.ok(&args), expected, "{user:?}");
    }
    store.fails(
        &["exec", "-u", "absent", "app", "id"],
        "unable to find user absent",
    );
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn ownership_survives_snapshots_and_volumes() {
    let Some(store) = Store::new("ownership") else {
        return;
    };
    store.ok(&[
        "snapshot",
        "service",
        "saved",
        "/entrypoint",
        "touch",
        "/var/lib/service/more",
    ]);
    assert_eq!(
        store.ok(&["run", "saved", "sh", "-c", LIST]),
        ". 70:71 2750\nmore 70:71 644\nnew 70:71 644\nseed 70:71 600\n"
    );
    store.ok(&["volume", "create", "state"]);
    let mount = ["run", "-v", "state:/var/lib/service", "service"];
    store.ok(&[&mount[..], &["/entrypoint", "true"]].concat());
    assert_eq!(
        store.ok(&[&mount[..], &["stat", "-c", "%u:%g", "/var/lib/service/new"]].concat()),
        "70:71\n"
    );
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS, bridge tools and delegated subordinate IDs"]
fn every_user_can_listen_on_ports_below_1024() {
    let Some(store) = Store::new("low-ports") else {
        return;
    };
    let serve = r#"
        echo served | nc -l -p 80 &
        for attempt in 1 2 3 4 5 6 7 8 9 10; do
            if reply=$(nc 127.0.0.1 80 </dev/null 2>/dev/null); then break; fi
            sleep 0.1
        done
        echo "$(id -u) $reply"
    "#;
    for (mode, options, program, expected) in [
        ("loopback", &["-u", "1234"][..], &[][..], "1234 served\n"),
        ("bridge", &["-u", "service"], &[], "70 served\n"),
        ("loopback", &[], &[], "0 served\n"),
        ("loopback", &[], &["/entrypoint"], "70 served\n"),
    ] {
        let args = [
            &["run", "--network", mode],
            options,
            &["service"],
            program,
            &["sh", "-c", serve],
        ]
        .concat();
        assert_eq!(store.ok(&args), expected, "{mode} {options:?} {program:?}");
    }
    // Nothing can connect to an offline job, but its server must still start.
    let listen = "nc -l -p 80 & sleep 0.1; kill -0 $! && echo listening; kill $!";
    assert_eq!(
        store.ok(&["run", "-u", "1234", "service", "sh", "-c", listen]),
        "listening\n"
    );
}

const BOUNDING: &str = "sed -n 's/^CapBnd:[[:space:]]*0*//p' /proc/self/status";

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn capability_options_select_the_bounding_set() {
    let Some(store) = Store::new("capabilities") else {
        return;
    };
    for (options, expected) in [
        (&[][..], "a80425fb"),
        (&["--cap-add", "NET_ADMIN"], "a80435fb"),
        (&["--cap-drop=chown", "--cap-drop=CAP_FOWNER"], "a80425f2"),
        (
            &["--cap-drop", "ALL", "--cap-add", "net_bind_service"],
            "400",
        ),
        (&["--cap-drop", "ALL"], ""),
    ] {
        let args = [&["run"], options, &["service", "sh", "-c", BOUNDING]].concat();
        assert_eq!(store.ok(&args), format!("{expected}\n"), "{options:?}");
    }
    store.fails(
        &["run", "--cap-add", "NET", "service", "true"],
        "unknown capability",
    );
    store.fails(
        &["run", "--security-opt", "unknown=x", "service", "true"],
        "unsupported security option",
    );
    store.fails(
        &["run", "--security-opt", "seccomp=x", "service", "true"],
        "opening seccomp profile",
    );
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn setuid_programs_and_file_capabilities_work_unless_disabled() {
    let Some(store) = Store::new("setuid") else {
        return;
    };
    store.ok(&["snapshot", "service", "copy", "true"]);
    let read = r#"
        for program in plain setuid capable; do
            /$program /etc/shadow >/dev/null 2>&1 && echo $program
        done
        true
    "#;
    for image in ["service", "copy"] {
        for (options, expected) in [
            (&[][..], "setuid\ncapable\n"),
            (&["--read-only"], "setuid\ncapable\n"),
            (&["--security-opt", "no-new-privileges"], ""),
            (&["--cap-drop", "DAC_OVERRIDE"], "setuid\n"),
        ] {
            let args = [
                &["run", "-u", "service"],
                options,
                &[image, "sh", "-c", read],
            ]
            .concat();
            assert_eq!(store.ok(&args), expected, "{image} {options:?}");
        }
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn privileged_containers_can_administer_their_own_namespaces() {
    let Some(store) = Store::new("privileged") else {
        return;
    };
    let administer = r#"
        mount -t tmpfs none /mnt 2>/dev/null && echo mount
        ip link set lo down 2>/dev/null && echo network
        (echo 1 >/proc/sys/net/ipv4/ip_forward) 2>/dev/null && echo sysctl
        test -e /dev/kmsg && echo devices
        true
    "#;
    let run = ["run", "--network", "loopback"];
    let command = ["service", "sh", "-c", administer];
    for (options, expected) in [
        (&[][..], ""),
        (&["--cap-add=NET_ADMIN"], "network\n"),
        (&["--privileged"], "mount\nnetwork\nsysctl\ndevices\n"),
    ] {
        let args = [&run[..], options, &command].concat();
        assert_eq!(store.ok(&args), expected, "{options:?}");
    }
    store.ok(&["run", "-d", "--name", "app", "service", "sleep", "60"]);
    let exec =
        |options: &[&str]| store.ok(&[&["exec"], options, &["app", "sh", "-c", BOUNDING]].concat());
    assert_eq!(exec(&[]), "a80425fb\n");
    assert!(exec(&["--privileged"]).len() > 9);
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn a_host_without_subordinate_ids_runs_root_and_explains_the_rest() {
    let Some(store) = Store::new("undelegated") else {
        return;
    };
    // This namespace maps one ID, so the host's helpers cannot add a range.
    let run = |args: &[&str]| {
        Command::new("unshare")
            .args(["-Ur", env!("CARGO_BIN_EXE_bolt")])
            .args(args)
            .env("BOLT_HOME", store.0.join("store"))
            .output()
            .unwrap()
    };
    let root = run(&["run", "service", "id", "-u"]);
    assert_eq!(root.stdout, b"0\n", "{root:?}");
    for option in [["-u", "service"], ["--group-add", "media"]] {
        let output = run(&[&["run"], &option[..], &["service", "id"]].concat());
        assert_failed(&output, "need 65536 subordinate UIDs and GIDs");
    }
}

#[test]
#[ignore = "requires BOLT_TEST_ROOTFS and delegated subordinate IDs"]
fn a_host_without_the_mapping_helpers_names_them_and_stays_quiet_otherwise() {
    let Some(store) = Store::new("helpers") else {
        return;
    };
    // Hide one helper from this process only, with a runtime directory that
    // has no record of the account's keeper.
    let run = |args: &[&str]| {
        Command::new("unshare")
            .args(["--user", "--map-current-user", "--keep-caps", "--mount"])
            .args(["sh", "-ec"])
            .arg(
                r#"mount --bind /dev/null /usr/bin/newgidmap
                mount -t tmpfs none "/run/user/$(id -u)"
                exec "$@""#,
            )
            .args(["sh", env!("CARGO_BIN_EXE_bolt")])
            .args(args)
            .env("BOLT_HOME", store.0.join("store"))
            .output()
            .unwrap()
    };
    let root = run(&["run", "service", "id", "-u"]);
    assert_eq!(root.stdout, b"0\n", "{root:?}");
    assert!(root.stderr.is_empty(), "{root:?}");
    let named = run(&["run", "-u", "service", "service", "id"]);
    assert_failed(&named, "missing /usr/bin/newgidmap");
}
