//! Bolt's own upload routes, used by `bolt import` on a Mac.
use super::{read_reply, Server};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, os::unix::fs::MetadataExt};

/// Files of root in the container, which is this account on the host, and
/// of one more user.
fn tar_owned(files: &[(&str, &[u8], u64)]) -> Vec<u8> {
    let mut out = tar::Builder::new(Vec::new());
    for (name, data, uid) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o640);
        header.set_uid(*uid);
        header.set_gid(*uid);
        out.append_data(&mut header, name, *data).unwrap();
    }
    out.into_inner().unwrap()
}

fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let files: Vec<_> = files.iter().map(|(name, data)| (*name, *data, 0)).collect();
    tar_owned(&files)
}

/// What `docker save` writes for one image with one layer.
fn archive(name: &str) -> Vec<u8> {
    let layer = tar(&[("hello.txt", b"hello")]);
    let digest: String = Sha256::digest(&layer)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let config = json!({
        "architecture": arch, "os": "linux", "config": {"Cmd": ["/hello"]},
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{digest}")]}
    })
    .to_string();
    let manifest =
        json!([{"Config": "config.json", "RepoTags": [name], "Layers": ["layer.tar"]}]).to_string();
    tar(&[
        ("config.json", config.as_bytes()),
        ("layer.tar", &layer),
        ("manifest.json", manifest.as_bytes()),
    ])
}

/// Send the body in chunks of `step` bytes, as a streaming client does.
fn upload(server: &Server, path: &str, body: &[u8], step: Option<usize>) -> (u16, Value) {
    let mut stream = server.connect();
    match step {
        Some(step) => {
            write!(
                stream,
                "POST {path} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
            )
            .unwrap();
            for part in body.chunks(step) {
                write!(stream, "{:x}\r\n", part.len()).unwrap();
                stream.write_all(part).unwrap();
                stream.write_all(b"\r\n").unwrap();
            }
            stream.write_all(b"0\r\n\r\n").unwrap();
        }
        None => {
            write!(
                stream,
                "POST {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    }
    let mut data = String::new();
    std::io::Read::read_to_string(&mut stream, &mut data).unwrap();
    let code = data[9..12].parse().unwrap();
    let (_, text) = data.split_once("\r\n\r\n").unwrap();
    (code, serde_json::from_str(text).unwrap())
}

#[test]
fn the_store_reports_its_space() {
    let server = Server::start("import-space");
    let space = read_reply(server.request("POST", "/bolt/import/space", ""), 200);
    let (free, total) = (
        space["Free"].as_u64().unwrap(),
        space["Total"].as_u64().unwrap(),
    );
    assert!(free > 0 && free <= total, "{space}");
}

#[test]
fn volumes_arrive_once_and_hostile_archives_leave_nothing() {
    let server = Server::start("import-volumes");
    let files = tar_owned(&[
        ("data/a.txt", b"first", 0),
        ("b.txt", b"second", 0),
        ("theirs.txt", b"third", 1000),
    ]);
    let path = "/v1.44/bolt/import/volume?name=imported";
    let (code, reply) = upload(&server, path, &files, Some(7));
    assert_eq!((code, &reply), (200, &json!({"Name": "imported"})));
    let root = server.base.join("volumes/imported");
    assert_eq!(fs::read(root.join("data/a.txt")).unwrap(), b"first");
    let meta = fs::metadata(root.join("b.txt")).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o640);
    // Another container user keeps its own ID, so this account cannot read it.
    let theirs = fs::metadata(root.join("theirs.txt")).unwrap();
    assert_ne!(theirs.uid(), meta.uid());
    assert_eq!(theirs.len(), 5);
    let listed = server.call("GET", "/v1.44/volumes", 200);
    assert!(listed["Volumes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["Name"] == "imported"));

    // An existing volume is never filled again.
    let (code, reply) = upload(&server, path, &files, None);
    assert_eq!(code, 409, "{reply}");

    // An archive that leaves the volume fails and the volume is gone.
    let mut evil = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o644);
    let name = b"../escaped";
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_cksum();
    evil.append(&header, &b"evil"[..]).unwrap();
    let evil = evil.into_inner().unwrap();
    let (code, reply) = upload(&server, "/bolt/import/volume?name=evil", &evil, None);
    assert_eq!(code, 500, "{reply}");
    assert!(!server.base.join("volumes/evil").exists());
    assert!(!server.base.join("volumes/escaped").exists() && !server.base.join("escaped").exists());

    for bad in [
        "/bolt/import/volume",
        "/bolt/import/volume?name=a&x=1",
        "/bolt/import/volume?name=a&replace=1",
    ] {
        let (code, reply) = upload(&server, bad, &files, None);
        assert_eq!(code, 400, "{bad} {reply}");
    }
    let (code, _) = upload(&server, "/bolt/import/other?name=a", &files, None);
    assert_eq!(code, 404);
    // The server still answers normally.
    server.call("GET", "/v1.44/version", 200);
}

#[test]
fn images_arrive_under_their_name_and_replace_only_on_request() {
    let server = Server::start("import-images");
    let body = archive("other/app:2");
    let path = "/bolt/import/image?name=registry.test%2Fteam%2Fapp%3A2";
    let (code, reply) = upload(&server, path, &body, None);
    assert_eq!(code, 200, "{reply}");
    assert!(
        reply["Id"].as_str().unwrap().starts_with("sha256:"),
        "{reply}"
    );
    let images = server.call("GET", "/v1.44/images/json", 200);
    let tags: Vec<_> = images
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|i| i["RepoTags"].as_array().cloned().unwrap_or_default())
        .collect();
    assert!(
        tags.contains(&json!("registry.test/team/app:2")),
        "{images}"
    );
    let (code, _) = upload(&server, path, &body, Some(1000));
    assert_eq!(code, 409);
    let (code, reply) = upload(&server, &format!("{path}&replace=1"), &body, Some(1000));
    assert_eq!(code, 200, "{reply}");
    let (code, _) = upload(
        &server,
        "/bolt/import/image?name=broken:1",
        b"not an archive",
        None,
    );
    assert_eq!(code, 500);
    server.call("GET", "/v1.44/version", 200);
}

/// A server on a delegated host without `/run/user/UID`, as under a service
/// manager or in the Mac's VM, keeps the record of its mapped namespace in the
/// store. Its upload process is a member of that namespace already and must
/// not try to join it again. Needs `sudo` for a private mount of /run/user.
#[test]
fn uploads_of_a_server_without_a_login_runtime_folder_keep_container_users() {
    use std::{os::unix::fs::DirBuilderExt, process::Command, time::Instant};
    let usable = Command::new("sudo")
        .args(["-n", "true"])
        .status()
        .is_ok_and(|s| s.success());
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
    let delegated = fs::read_to_string("/etc/subuid").is_ok_and(|text| {
        text.lines()
            .any(|l| l.starts_with(&format!("{}:", user.trim())))
    });
    if !usable || !delegated {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI needs sudo and subuid delegation"
        );
        eprintln!("skipped: needs sudo and subuid delegation");
        return;
    }
    let base = std::env::temp_dir().join(format!("bolt-api-import-norun-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let socket = base.join("api.sock");
    // SAFETY: these calls have no arguments or failure mode.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let serve = format!(
        "mount -t tmpfs none /run/user && exec setpriv --reuid={uid} --regid={gid} --init-groups \
         env BOLT_HOME={} {} serve --socket {}",
        base.display(),
        env!("CARGO_BIN_EXE_bolt"),
        socket.display()
    );
    let process = Command::new("sudo")
        .args(["-n", "unshare", "-m", "sh", "-c", &serve])
        .stdin(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let server = Server { base, process };
    // The server runs as this account under a root sudo: end it by its socket.
    struct Stop(std::path::PathBuf);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = Command::new("pkill")
                .args([
                    "-TERM",
                    "-f",
                    &format!("serve --socket {}", self.0.display()),
                ])
                .status();
        }
    }
    let _stop = Stop(socket.clone());
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let files = tar_owned(&[("mine.txt", b"one", 0), ("theirs.txt", b"two", 1000)]);
    let (code, reply) = upload(&server, "/bolt/import/volume?name=kept", &files, None);
    assert_eq!((code, &reply), (200, &json!({"Name": "kept"})));
    let root = server.base.join("volumes/kept");
    let mine = fs::metadata(root.join("mine.txt")).unwrap();
    let theirs = fs::metadata(root.join("theirs.txt")).unwrap();
    assert_eq!(mine.uid(), uid);
    assert_ne!(theirs.uid(), uid);
}
