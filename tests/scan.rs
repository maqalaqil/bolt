//! `bolt scan` with a stand-in for Grype that checks the image it receives:
//! BOLT_TEST_ROOTFS=/path/alpine.tgz cargo test --test scan -- --ignored
use std::{
    env,
    fs::{self, File},
    io::Read,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-{name}-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::create_dir(path.join("store")).unwrap();
        fs::create_dir(path.join("path")).unwrap();
        Self(path)
    }

    fn bolt(&self, args: &[&str]) -> Output {
        let path = format!("{}:/usr/bin:/bin", self.0.join("path").display());
        Command::new(env!("CARGO_BIN_EXE_bolt"))
            .args(args)
            .env("PATH", path)
            .env("BOLT_HOME", self.0.join("store"))
            .output()
            .unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // Files of other container users need the mapped namespace.
        let _ = Command::new(env!("CARGO_BIN_EXE_bolt"))
            .args(["unshare", "rm", "-rf"])
            .arg(&self.0)
            .env("BOLT_HOME", self.0.join("store"))
            .output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The test root filesystem plus one file that only UID 1001 can read.
fn image(path: &Path) {
    let rootfs = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    let mut bytes = fs::read(rootfs).unwrap();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut plain = Vec::new();
        let mut decoder = flate2::read::MultiGzDecoder::new(&bytes[..]);
        decoder.read_to_end(&mut plain).unwrap();
        bytes = plain;
    }
    let mut input = tar::Archive::new(&bytes[..]);
    let mut output = tar::Builder::new(File::create(path).unwrap());
    for entry in input.entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry.path().unwrap().into_owned();
        let mut header = entry.header().clone();
        match entry.link_name().unwrap().map(|link| link.into_owned()) {
            Some(link) => output.append_link(&mut header, name, link).unwrap(),
            None => output.append_data(&mut header, name, &mut entry).unwrap(),
        }
    }
    let mut header = tar::Header::new_gnu();
    header.set_uid(1001);
    header.set_gid(1001);
    header.set_mode(0o600);
    header.set_size(7);
    output
        .append_data(&mut header, "srv/package.json", &b"private"[..])
        .unwrap();
    output.finish().unwrap();
}

const GRYPE: &str = r#"#!/bin/sh
[ "$1" = --version ] && exit 0
dir=${1#oci-dir:}
shift
echo "$1 $2 $3 $4 ${6%%=*} $7 $8"
cat > "${6#json=}" <<'END'
{"matches": [{"vulnerability": {"severity": "High", "fix": {"state": "fixed"}}}],
 "descriptor": {"version": "0.99.1"}}
END
for blob in "$dir"/blobs/sha256/*; do
    [ "$(sha256sum < "$blob" | cut -d' ' -f1)" = "${blob##*/}" ] || echo "bad digest"
    tar xOf "$blob" srv/package.json 2>/dev/null
done
tar tf "$dir"/blobs/sha256/"$(ls -S "$dir/blobs/sha256" | head -1)" | grep -c '^lib/apk/db/installed$'
exit 2
"#;

#[test]
#[ignore = "set BOLT_TEST_ROOTFS"]
fn passes_the_whole_image_to_grype_and_cleans_up() {
    let dir = Dir::new("scan");
    let archive = dir.0.join("image.tar");
    image(&archive);
    let out = dir.bolt(&["import", "web:1", archive.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");

    let out = dir.bolt(&["scan", "web:1"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs Grype"));

    let grype = dir.0.join("path/grype");
    fs::write(&grype, GRYPE).unwrap();
    fs::set_permissions(&grype, fs::Permissions::from_mode(0o755)).unwrap();
    // A launch gives the image's files to their own users.
    let out = dir.bolt(&["run", "web:1", "/bin/true"]);
    assert!(out.status.success(), "{out:?}");
    let out = dir.bolt(&["scan", "--json", "--fail-on", "high", "web:1"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let expected = "--name web:1 -o json json --fail-on high\nprivate1\n";
    assert_eq!(text, expected);
    for entry in fs::read_dir(dir.0.join("store")).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().starts_with(".scan"), "{name:?}");
    }
    // Later looks at the results do not need the scanner.
    fs::remove_file(&grype).unwrap();
    let out = dir.bolt(&["scan", "--history", "--json", "web:1"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let records: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1, "{records}");
    assert_eq!(records[0]["findings"]["high"], 1, "{records}");
    let image = records[0]["image"].as_str().unwrap();
    assert!(image.starts_with("sha256:"), "{records}");
    let out = dir.bolt(&["scan", "--history", "web:2"]);
    assert_eq!(out.status.code(), Some(125), "{out:?}");
}
