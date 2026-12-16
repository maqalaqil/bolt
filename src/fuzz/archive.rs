use super::{damage, run, Random};
use crate::image;
use std::{
    cell::Cell,
    env, fs,
    os::unix::fs::{symlink, MetadataExt},
    path::{Path, PathBuf},
};

/// Names that collide, climb out of the tree or go through earlier links.
const NAMES: [&str; 22] = [
    "a",
    "a/b",
    "a/b/c",
    "b",
    "link",
    "link/x",
    "link/canary",
    "link/a/canary",
    "../canary",
    "../../canary",
    "a/../../canary",
    "a/../b",
    "/canary",
    "./a",
    "a//b",
    "a/./b",
    ".",
    "..",
    "/",
    "etc/passwd",
    "bin",
    "dev/null",
];
const TARGETS: [&str; 12] = [
    "..",
    "../..",
    "../canary",
    "../../canary",
    ".",
    "a",
    "link",
    "/",
    "/proc/self/cwd",
    "a/../..",
    "outside",
    "",
];

#[derive(Debug)]
struct Entry {
    kind: u8,
    name: String,
    link: String,
    mode: u32,
    data: Vec<u8>,
}

fn entries(random: &mut Random, outside: &str) -> Vec<Entry> {
    let place = |random: &mut Random, list: &[&str]| match *random.pick(list) {
        "/canary" | "outside" => outside.to_owned(),
        name => name.to_owned(),
    };
    (0..=random.below(8))
        .map(|_| Entry {
            // File, hard link, symlink, devices, directory, FIFO, sparse,
            // long names and extended headers.
            kind: *random.pick(b"0000012223455556gLKxS7"),
            name: place(random, &NAMES),
            link: place(random, &TARGETS),
            mode: *random.pick(&[0o644, 0o755, 0, 0o4755, 0o7777, u32::MAX]),
            data: match random.below(4) {
                0 => b"20 path=../canary\n30 linkpath=/\n".to_vec(),
                1 => b"../../canary\0".to_vec(),
                n => vec![b'x'; n * 300],
            },
        })
        .collect()
}

fn octal(field: &mut [u8], value: u64) {
    let text = format!("{value:0width$o}", width = field.len() - 1);
    let text = &text.as_bytes()[text.len() + 1 - field.len()..];
    field[..text.len()].copy_from_slice(text);
}

fn encode(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        let mut header = [0u8; 512];
        let name = entry.name.as_bytes();
        header[..name.len().min(100)].copy_from_slice(&name[..name.len().min(100)]);
        octal(&mut header[100..108], entry.mode.into());
        octal(&mut header[108..116], 0);
        octal(&mut header[116..124], 0);
        octal(&mut header[124..136], entry.data.len() as u64);
        octal(&mut header[136..148], 0);
        header[156] = entry.kind;
        let link = entry.link.as_bytes();
        header[157..157 + link.len().min(100)].copy_from_slice(&link[..link.len().min(100)]);
        header[257..265].copy_from_slice(b"ustar\x0000");
        header[148..156].fill(b' ');
        let sum: u64 = header.iter().map(|b| u64::from(*b)).sum();
        octal(&mut header[148..155], sum);
        out.extend(header);
        out.extend(&entry.data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// A directory with a file next to the new tree, and the trees that got files.
struct Area(PathBuf, Cell<u64>);

impl Area {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("bolt-fuzz-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("canary"), "safe").unwrap();
        Self(path, Cell::new(0))
    }

    fn canary(&self) -> String {
        self.0.join("canary").to_str().unwrap().to_owned()
    }

    /// Extract and compare everything outside the new tree.
    fn extract(&self, archive: &[u8]) {
        let before = self.0.join("canary").metadata().unwrap();
        let root = self.0.join("root");
        let _ = image::unpack(archive, Some(&root), &self.0.join("index"));
        let after = self.0.join("canary").metadata().unwrap();
        assert_eq!(fs::read(self.0.join("canary")).unwrap(), b"safe");
        assert_eq!(
            before.mode(),
            after.mode(),
            "changed the mode outside the tree"
        );
        assert_eq!(
            before.nlink(),
            after.nlink(),
            "linked a file from outside the tree"
        );
        assert_eq!(
            before.mtime(),
            after.mtime(),
            "touched a file outside the tree"
        );
        for entry in fs::read_dir(&self.0).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(
                ["canary", "root", "index"]
                    .iter()
                    .any(|known| name == *known),
                "created {name:?} outside the tree"
            );
        }
        open(&root);
        if fs::read_dir(&root).is_ok_and(|mut files| files.next().is_some()) {
            self.1.set(self.1.get() + 1);
        }
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_file(self.0.join("index"));
        assert!(!root.exists(), "left the tree behind");
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        open(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Make extracted directories removable.
fn open(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            open(&entry.path());
        }
    }
}

#[test]
fn fuzz_archives_stay_inside_their_tree() {
    let area = Area::new("archive");
    let canary = area.canary();
    run(
        4_000,
        |random| entries(random, &canary),
        |entries| area.extract(&encode(entries)),
    );
    eprintln!("{} trees received files", area.1.get());
    // Archives that all fail at the first entry would prove nothing.
    assert!(area.1.get() > 0);
}

#[test]
fn fuzz_damaged_archives_never_panic() {
    let area = Area::new("damaged");
    let canary = area.canary();
    run(
        4_000,
        |random| {
            let mut bytes = encode(&entries(random, &canary));
            damage(random, &mut bytes);
            bytes
        },
        |bytes| area.extract(bytes),
    );
}

/// The checks above must notice an extraction that leaves the tree.
#[test]
fn the_archive_check_detects_an_escape() {
    let area = Area::new("selftest");
    symlink(area.canary(), area.0.join("escaped")).unwrap();
    let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| area.extract(&[])));
    assert!(found.is_err());
}
